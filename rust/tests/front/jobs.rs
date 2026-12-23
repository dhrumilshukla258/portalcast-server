//! The nightly jobs, the backup and the online lists, and Node's calls about them.

use super::*;

#[test]
fn node_asks_for_the_nightly_backup_and_gets_a_checked_copy() {
    let front = start();
    let folder = front.data.join("backups");
    let request = format!(
        "GET /api/test/backup?folder={} HTTP/1.1\r\n",
        folder.display().to_string().replace('\\', "/")
    );
    let answer = json_body(&exchange(front.port, &request, ""));
    let summary = answer["summary"]
        .as_str()
        .unwrap_or_else(|| panic!("{answer}"));
    assert!(
        summary.contains("checked, 0 old backup(s) removed"),
        "{summary}"
    );
    assert!(folder.join("portalcast-2026-12-04.db").is_file());
}

#[cfg(unix)]
#[test]
fn the_online_lists_are_fetched_here_and_node_hears_which() {
    // As the last run kept them: current ones, so nothing is asked of anyone.
    let now = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .unwrap();
    let at = u64::try_from(now.as_millis()).unwrap() - 60_000;
    let chart = serde_json::json!({ "key": "netflix:US", "title": "T", "tmdb": [], "names": [["movie", "N"]] });
    let kept = serde_json::json!({
        "tzOffsetMin": 0,
        "chartCountry": "US",
        "trending": { "at": at, "value": { "movie": [1, 2], "series": [3] } },
        "netflix": { "at": at, "lists": { "US": chart } },
        "countries": {},
        "onAir": null,
    });
    let front = start_prepared(&[("TZ", "UTC")], |data| {
        std::fs::write(data.join("online-lists.json"), kept.to_string()).unwrap();
        Stdio::inherit()
    });
    let deadline = Instant::now() + Duration::from_secs(10);
    let told = loop {
        let told = json_body(&exchange(front.port, "GET /test/online HTTP/1.1\r\n", ""));
        if told["stamps"].is_object() {
            break told;
        }
        assert!(Instant::now() < deadline, "{told}");
        std::thread::sleep(Duration::from_millis(50));
    };
    assert_eq!(told["online"], "rust");
    assert_eq!(told["stamps"]["trending"], at.to_string());
    let charts = told["stamps"]["charts"].as_str().unwrap();
    assert!(charts.starts_with(&at.to_string()), "{charts}");
}

#[test]
fn the_online_lists_can_be_left_to_node() {
    let front = start_with(&[("RUST_LEAVE", "online")]);
    let told = json_body(&exchange(front.port, "GET /test/online HTTP/1.1\r\n", ""));
    assert_eq!(told["online"], "node");
    // How Node is started.
    assert_eq!(told["options"][0], "--max-semi-space-size=4", "{told}");
    let want = jobs_call(&front, "POST", "/home/want", r#"{"countries":["US"]}"#);
    assert_eq!(want["status"], 404);
}

#[cfg(unix)]
#[test]
fn without_the_saved_settings_node_keeps_the_jobs_and_the_lists() {
    let front = start_prepared(&[("TZ", "UTC")], |data| {
        let text = "this is no database, however long it goes on".repeat(100);
        std::fs::write(data.join("database.db"), text).unwrap();
        Stdio::inherit()
    });
    let told = json_body(&exchange(front.port, "GET /test/online HTTP/1.1\r\n", ""));
    assert_eq!(told["online"], "node");
    assert_eq!(
        jobs_call(&front, "POST", "/jobs/hello", "{}")["jobs"],
        "node"
    );
}

#[cfg(unix)]
#[test]
fn what_only_nodes_env_file_says_leaves_them_to_node() {
    let file = std::env::temp_dir().join(format!("pc-front-env-{}", std::process::id()));
    std::fs::write(&file, "TMDB_API_READ_TOKEN=x\n").unwrap();
    let front = start_with(&[
        ("TZ", "UTC"),
        ("DOTENV_CONFIG_PATH", file.to_str().unwrap()),
    ]);
    let told = json_body(&exchange(front.port, "GET /test/online HTTP/1.1\r\n", ""));
    assert_eq!(told["online"], "node");
    // The jobs do not go by that key.
    assert_eq!(
        jobs_call(&front, "POST", "/jobs/hello", "{}")["jobs"],
        "rust"
    );
    let _ = std::fs::remove_file(file);
}

/// One of Node's calls about the jobs: who has them, the status and the answer.
fn jobs_call(front: &Front, method: &str, path: &str, body: &str) -> serde_json::Value {
    let query = url::form_urlencoded::Serializer::new(String::new())
        .append_pair("method", method)
        .append_pair("path", path)
        .append_pair("body", body)
        .finish();
    let request = format!("GET /test/jobs?{query} HTTP/1.1\r\n");
    json_body(&exchange(front.port, &request, ""))
}

#[cfg(unix)]
#[test]
fn the_nightly_jobs_run_here_in_one_queue_with_nodes() {
    let front = start_with(&[("TZ", "UTC")]);
    let call = |method: &str, path: &str, body: &str| jobs_call(&front, method, path, body);
    let hello = call("POST", "/jobs/hello", "{}");
    assert_eq!(hello["jobs"], "rust");
    assert_eq!(hello["said"]["rust"], true);
    let job = |name: &str| {
        let list = call("GET", "/jobs/list", "");
        let items = list["said"]["items"].as_array().unwrap().clone();
        let found = items.into_iter().find(|item| item["name"] == name);
        found.expect("the job")
    };
    assert_eq!(job("backup")["schedule"], "daily at 04:00");

    // Node has the turn: what an admin starts here waits for it.
    let turn = call("POST", "/jobs/turn", r#"{"ticket":7}"#);
    assert_eq!(turn["said"]["granted"], true);
    let started = call("POST", "/jobs/run", r#"{"name":"backup"}"#);
    assert_eq!(started["said"]["started"], true);
    std::thread::sleep(Duration::from_millis(300));
    assert_eq!(job("backup")["queued"], true);
    call("POST", "/jobs/done", r#"{"ticket":7}"#);
    let ended = |name: &str| {
        let deadline = Instant::now() + Duration::from_secs(30);
        loop {
            let item = job(name);
            if item["lastEnd"].is_string() {
                return item;
            }
            assert!(Instant::now() < deadline, "{item}");
            std::thread::sleep(Duration::from_millis(50));
        }
    };
    let backup = ended("backup");
    assert!(
        backup["lastResult"].as_str().unwrap().contains("checked"),
        "{backup}"
    );
    let copies = std::fs::read_dir(front.data.join("backups")).unwrap();
    assert_eq!(copies.count(), 1);

    // The integrity job has Node repair its tables, with this start's token.
    let conn = rusqlite::Connection::open(front.data.join("database.db")).unwrap();
    conn.execute_batch(
        "PRAGMA foreign_keys=OFF; INSERT INTO content_genres (contentId, value) VALUES ('gone', 'Drama');",
    )
    .unwrap();
    call("POST", "/jobs/run", r#"{"name":"integrity"}"#);
    let integrity = ended("integrity");
    assert_eq!(integrity["lastError"], serde_json::Value::Null);
    let report = call("GET", "/jobs/list", "")["said"]["integrity"].clone();
    assert_eq!(report["repaired"]["orphanTags"], 3, "{integrity}");
    // Anybody else who asks for it is refused.
    let outside = exchange(
        front.port,
        "POST /__front/jobs-repair HTTP/1.1\r\nX-Portalcast-Call: guess\r\n",
        "{}",
    );
    assert!(outside.starts_with("HTTP/1.1 404"), "{outside}");
    let other = call("POST", "/jobs/run", r#"{"name":"people"}"#);
    assert_eq!(other["status"], 404);
}

#[test]
fn the_nightly_jobs_can_be_left_to_node() {
    let front = start_with(&[("RUST_LEAVE", "jobs")]);
    let hello = jobs_call(&front, "POST", "/jobs/hello", "{}");
    assert_eq!(hello["jobs"], "node");
    assert_eq!(hello["said"]["rust"], false);
    let list = jobs_call(&front, "GET", "/jobs/list", "");
    assert_eq!(list["status"], 404);
}
