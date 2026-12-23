//! The whole program at once, with everything on.

use super::*;

#[test]
fn a_stand_in_for_tmdb_elsewhere_ends_the_start() {
    let data = std::env::temp_dir().join(format!("pc-front-refused-{}", std::process::id()));
    std::fs::create_dir_all(&data).unwrap();
    let mut child = Command::new(env!("CARGO_BIN_EXE_portalcast"))
        .env("PORT", free_port().to_string())
        .env("PORTALCAST_NODE_ENTRY", "none.mjs")
        .env("SQLITE_DB_PATH", &data)
        .env("PORTALCAST_TEST_TMDB", "http://192.168.1.5:4000/3")
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::piped())
        .spawn()
        .expect("start the front door");
    let deadline = Instant::now() + Duration::from_secs(20);
    let ended = loop {
        match child.try_wait().unwrap() {
            Some(status) => break Some(status),
            None if Instant::now() > deadline => break None,
            None => std::thread::sleep(Duration::from_millis(50)),
        }
    };
    let _ = child.kill();
    let mut log = String::new();
    child
        .stderr
        .take()
        .unwrap()
        .read_to_string(&mut log)
        .unwrap();
    let is_empty = std::fs::read_dir(&data).unwrap().next().is_none();
    let _ = std::fs::remove_dir_all(&data);
    assert!(ended.is_some_and(|status| !status.success()), "{log}");
    assert!(log.contains("PORTALCAST_TEST_TMDB is for tests"), "{log}");
    assert!(!log.contains("192.168.1.5"), "{log}");
    assert!(is_empty, "nothing was begun");
}

#[cfg(unix)]
#[test]
fn everything_on_starts_without_a_line_about_a_failure() {
    let front = start_prepared(&[("TZ", "UTC"), ("PORTALCAST_PROVIDER", "rust")], |data| {
        std::fs::File::create(data.join("front.log"))
            .unwrap()
            .into()
    });
    for path in ["/test/online", "/api/v2/movies"] {
        exchange(front.port, &format!("GET {path} HTTP/1.1\r\n"), "");
    }
    std::thread::sleep(Duration::from_secs(3));
    let log = std::fs::read_to_string(front.data.join("front.log")).unwrap();
    assert!(log.contains("front_listening"), "{log}");
    for line in log.lines() {
        // Every line is an event; a panic is none.
        let event: serde_json::Value =
            serde_json::from_str(line).unwrap_or_else(|_| panic!("{line}"));
        let name = event["event"].as_str().unwrap_or("");
        let is_bad = [
            "_failed",
            "_unavailable",
            "_unreadable",
            "_unusable",
            "_left_to_node",
            "_not_told",
        ]
        .iter()
        .any(|end| name.ends_with(end));
        assert!(!is_bad && event.get("error").is_none(), "{line}");
    }
}
