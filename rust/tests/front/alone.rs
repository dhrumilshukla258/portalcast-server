//! The server without Node (`PORTALCAST_ALONE=1`, rust/src/alone.rs).

use super::*;
use serde_json::{Value, json};

/// A data folder that outlives the servers started on it.
struct Folder(std::path::PathBuf);

impl Folder {
    fn new() -> Folder {
        let folder = std::env::temp_dir().join(format!("pc-alone-{}", random_text()));
        std::fs::create_dir_all(&folder).unwrap();
        Folder(folder)
    }
}

impl Drop for Folder {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(&self.0);
    }
}

/// There is no program to start as Node: a server that wanted one would end.
fn start_alone(folder: &Folder) -> Front {
    start_with(&[
        ("PORTALCAST_ALONE", "1"),
        ("PORTALCAST_NODE", "there-is-no-node"),
        ("SQLITE_DB_PATH", folder.0.to_str().unwrap()),
        ("TZ", "UTC"),
        ("JWT_SECRET", ""),
        ("ADMIN_PASSWORD", ""),
        ("ADMIN_EMAIL", ""),
        ("RUST_LEAVE", ""),
    ])
}

fn asked(front: &Front, request: &str, head: &str) -> (u16, Value) {
    let answer = exchange(front.port, &format!("{request} HTTP/1.1\r\n{head}"), "");
    let status = answer[9..12].parse().unwrap();
    let body = answer.split_once("\r\n\r\n").map_or("", |(_, body)| body);
    (status, serde_json::from_str(body).unwrap_or_default())
}

/// As Docker stops it. The answer: whether it ended well.
fn stop(front: &mut Front) -> bool {
    if cfg!(unix) {
        let id = front.child.id().to_string();
        let told = Command::new("kill").args(["-TERM", &id]).status();
        assert!(told.unwrap().success());
    } else {
        front.child.kill().unwrap();
    }
    let deadline = Instant::now() + Duration::from_secs(20);
    loop {
        if let Some(status) = front.child.try_wait().unwrap() {
            return status.success() || !cfg!(unix);
        }
        assert!(Instant::now() < deadline, "it does not stop");
        std::thread::sleep(Duration::from_millis(50));
    }
}

/// One route of each area, for the admin.
fn every_area_answers(front: &Front, head: &str) {
    for path in [
        "/api/user/profile",
        "/api/v2/provider-key",
        "/api/v2/health/iptv",
        "/api/profiles",
        "/api/config",
        "/api/admin/settings",
        "/api/admin/jobs",
        "/api/admin/security/summary",
        "/api/admin/users",
        "/api/admin/genres?type=movie",
        "/api/admin/stream-failures",
        "/api/admin/overview",
        "/api/admin/streams",
        "/api/admin/libraries",
        "/api/admin/title-words/1",
    ] {
        let (status, said) = asked(front, &format!("GET {path}"), head);
        assert_eq!(status, 200, "{path}: {said}");
    }
}

/// What the web app asks after the first sign-in: Home and what is behind it, Movies, Series, Live TV, Sports. There is
/// no provider yet.
fn what_the_apps_ask_first(front: &Front, head: &str) {
    for path in [
        "/api/v2/home",
        "/api/v2/home?type=movie",
        "/api/v2/discover/facets",
        "/api/v2/discover/browse?type=movie&page=1",
        "/api/v2/discover/recommendations",
        "/api/v2/people",
        "/api/v2/movies?category=*&page=1",
        "/api/v2/movies?category=*&page=1&search=amber",
        "/api/v2/series?category=*&page=1",
        "/api/v2/series?category=*&page=1&search=amber",
        "/api/v2/epg/window?hours=6",
        "/api/v2/sports?days=2",
        "/api/v2/sports/leagues",
        "/api/user/progress",
        "/api/user/list",
        "/api/user/list/ids",
        "/api/user/hidden",
        "/api/user/hidden/cards",
        "/api/user/watched",
        "/api/admin/setup-guide",
    ] {
        let (status, said) = asked(front, &format!("GET {path}"), head);
        assert_eq!(status, 200, "{path}: {said}");
    }
    // No categories and no channels: the app is sent to the refresh, which has nobody to ask.
    for (path, kind) in [
        ("groups", "groups"),
        ("groups?all=true", "groups"),
        ("channels", "channels"),
        ("movie-groups", "movie-groups"),
        ("series-groups", "series-groups"),
    ] {
        let answer = exchange(
            front.port,
            &format!("GET /api/v2/{path} HTTP/1.1\r\n{head}"),
            "",
        );
        assert!(answer.starts_with("HTTP/1.1 302"), "{path}: {answer}");
        let place = format!("/api/v2/refresh-{kind}");
        assert!(
            answer.contains(&format!("location: {place}\r\n")),
            "{answer}"
        );
        let (status, said) = asked(front, &format!("GET {place}"), head);
        assert_eq!((status, &said["success"]), (500, &json!(false)), "{place}");
    }
}

#[test]
fn a_new_install_runs_without_node_and_starts_again() {
    let folder = Folder::new();
    let mut front = start_alone(&folder);
    assert_eq!(
        asked(&front, "GET /api/health", ""),
        (200, json!({ "status": "ok" }))
    );
    let password = random_text();
    let new = json!({ "email": "boss@example.org", "name": "Boss", "password": password });
    let made = post_json(&front, "/api/auth/setup", "", new);
    assert!(made.starts_with("HTTP/1.1 200"), "{made}");
    let who = json!({ "email": "boss@example.org", "password": password });
    let sign_in = |front: &Front| {
        let said = post_json(front, "/api/auth/login", "", who.clone());
        assert!(said.starts_with("HTTP/1.1 200"), "{said}");
        let said = json_body(&said);
        let token = said["accessToken"].as_str().or(said["token"].as_str());
        let token = token.expect("a token");
        format!("Authorization: Bearer {token}\r\n")
    };
    let head = sign_in(&front);
    every_area_answers(&front, &head);

    // Nothing needs the owner of a new install (notices.rs has not looked yet).
    let (_, overview) = asked(&front, "GET /api/admin/overview", &head);
    assert_eq!(overview["needs"]["notices"], json!([]), "{overview}");

    // The gates decide as with Node.
    assert_eq!(asked(&front, "GET /api/admin/settings", "").0, 401);
    // A link nobody made, and a browser that asks first.
    let link = format!("/api/v2/download?t={}", "f".repeat(32));
    for path in ["/api/proxy", &link, "/live.m3u8?t=x"] {
        let said = asked(&front, &format!("GET {path}"), "");
        assert_eq!(said, (401, json!({ "error": "Unauthorized" })), "{path}");
    }
    let first = "Origin: https://app.example.org\r\nAccess-Control-Request-Method: PUT\r\n";
    let said = exchange(
        front.port,
        &format!("OPTIONS /api/user/preferences HTTP/1.1\r\n{first}"),
        "",
    );
    assert!(said.starts_with("HTTP/1.1 200"), "{said}");
    assert!(said.contains("access-control-allow-methods: PUT"), "{said}");
    let (_, health) = asked(&front, "GET /api/health", &head);
    assert_eq!(health["provider"], "stalker", "{health}");
    assert!(health["uptimeSeconds"].is_u64(), "{health}");
    // The catalog's copy is made without a setting for it: soon these answer.
    what_the_apps_ask_first(&front, &head);
    // What nobody answers yet says so, at once.
    let (status, said) = asked(&front, "GET /api/v2/debug/epg", &head);
    assert_eq!(status, 501, "{said}");
    assert!(said["error"].as_str().unwrap().contains("without Node"));

    // A changed setting counts, and the server has it when it starts again.
    let saved = exchange(
        front.port,
        &format!(
            "PUT /api/admin/settings/backupKeep HTTP/1.1\r\nContent-Type: application/json\r\n{head}"
        ),
        r#"{"value":3}"#,
    );
    assert!(saved.starts_with("HTTP/1.1 200"), "{saved}");
    assert!(stop(&mut front), "it ends well");
    drop(front);
    let front = start_alone(&folder);
    let head = sign_in(&front);
    every_area_answers(&front, &head);
    let (_, page) = asked(&front, "GET /api/admin/settings", &head);
    let all = page["settings"].as_array().unwrap();
    let kept = all.iter().find(|s| s["key"] == "backupKeep").unwrap();
    assert_eq!(kept["value"], 3);
}

#[test]
fn nothing_can_be_left_to_a_node_that_is_not_there() {
    let folder = Folder::new();
    let log = folder.0.join("front.log");
    let mut child = Command::new(env!("CARGO_BIN_EXE_portalcast"))
        .env("PORT", free_port().to_string())
        .env("PORTALCAST_ALONE", "1")
        .env("RUST_LEAVE", "titles")
        .env("SQLITE_DB_PATH", &folder.0)
        .stdout(Stdio::null())
        .stderr(std::fs::File::create(&log).unwrap())
        .spawn()
        .unwrap();
    assert!(!child.wait().unwrap().success());
    let said = std::fs::read_to_string(&log).unwrap();
    assert!(said.contains("RUST_LEAVE leaves areas to Node"), "{said}");
    assert!(
        !folder.0.join("database.db").exists(),
        "nothing was touched"
    );
}
