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
    start_alone_with(folder, &[])
}

fn start_alone_with(folder: &Folder, more: &[(&str, &str)]) -> Front {
    let usual = [
        ("PORTALCAST_ALONE", "1"),
        ("PORTALCAST_NODE", "there-is-no-node"),
        ("SQLITE_DB_PATH", folder.0.to_str().unwrap()),
        ("TZ", "UTC"),
        ("JWT_SECRET", ""),
        ("ADMIN_PASSWORD", ""),
        ("ADMIN_EMAIL", ""),
        ("RUST_LEAVE", ""),
        ("PUBLIC_BASE_URL", ""),
    ];
    start_with(&[&usual[..], more].concat())
}

/// The folder a server of this version with Node left, by the recorded database of it (storage-steps.json), and the
/// secret its credentials are sealed with.
fn left_by(version: &str) -> (Folder, String) {
    let text = include_str!("../cases/storage-steps.json");
    let all: Value = serde_json::from_str(text).unwrap();
    let name = format!("a database of {version}");
    let mut cases = all["cases"].as_array().unwrap().iter();
    let case = cases.find(|case| case["name"] == name).unwrap();
    let mut schema = &all["schemas"][version];
    if let Some(same) = schema.as_str() {
        schema = &all["schemas"][same];
    }
    let folder = Folder::new();
    let c = rusqlite::Connection::open(folder.0.join("database.db")).unwrap();
    c.execute_batch("PRAGMA journal_mode=WAL").unwrap();
    for sql in [schema, &case["sql"]] {
        for sql in sql.as_array().unwrap() {
            c.execute_batch(sql.as_str().unwrap()).unwrap();
        }
    }
    portalcast_base::testing::fill(&c, &case["before"]);
    (folder, all["secret"].as_str().unwrap().to_string())
}

/// What the program takes: how long until it answers, and its memory then and at most (Linux). One line of the log.
fn measured(what: &str, front: &Front, begun: Instant) {
    let took = begun.elapsed().as_millis();
    let status = std::fs::read_to_string(format!("/proc/{}/status", front.child.id()));
    let status = status.unwrap_or_default();
    let of = |name: &str| {
        let mut lines = status.lines();
        let line = lines.find_map(|line| line.strip_prefix(name)).unwrap_or("");
        line.trim_start_matches(':').trim().to_string()
    };
    let (now, most) = (of("VmRSS"), of("VmHWM"));
    eprintln!("measured: {what}: answers after {took} ms, memory {now}, at most {most}");
}

fn asked(front: &Front, request: &str, head: &str) -> (u16, Value) {
    let answer = exchange(front.port, &format!("{request} HTTP/1.1\r\n{head}"), "");
    let status = answer[9..12].parse().unwrap();
    let body = answer.split_once("\r\n\r\n").map_or("", |(_, body)| body);
    (status, serde_json::from_str(body).unwrap_or_default())
}

fn body_of(answer: &str) -> &str {
    answer.split_once("\r\n\r\n").map_or("", |(_, body)| body)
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
    let begun = Instant::now();
    let mut front = start_alone(&folder);
    measured("a new install", &front, begun);
    assert_eq!(
        asked(&front, "GET /api/health", ""),
        (200, json!({ "status": "ok" }))
    );
    // A word that hapi refused.
    let password = format!("prototype-{}", random_text());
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
    what_only_node_answered(&front, &head);
    // A person TMDB was never asked about, and cannot be asked about here: what is stored of them.
    let c = rusqlite::Connection::open(folder.0.join("database.db")).unwrap();
    c.busy_timeout(Duration::from_secs(5)).unwrap();
    c.execute(
        "INSERT INTO people (id, name, tmdbPersonId) VALUES (7, 'Ann Actor', 18)",
        [],
    )
    .unwrap();
    drop(c);
    let (status, page) = asked(&front, "GET /api/v2/people/7", &head);
    assert_eq!(status, 200, "{page}");
    assert_eq!(page["person"]["name"], "Ann Actor", "{page}");
    assert_eq!(page["credits"], json!([]), "{page}");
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
    let database = folder.0.join("database.db");
    let codes = || -> Vec<String> {
        let c = rusqlite::Connection::open(&database).unwrap();
        let mut all = c
            .prepare("SELECT deviceCode FROM device_codes ORDER BY 1")
            .unwrap();
        let rows = all.query_map([], |r| r.get(0)).unwrap();
        rows.map(Result::unwrap).collect()
    };
    let made = codes();
    assert_eq!(made.len(), 1, "the code of a TV that asked");
    let old =
        "INSERT INTO device_codes (deviceCode, userCode, status, expiresAt, createdAt, updatedAt)
               VALUES ('old', 'OLD234', 'pending', ?1, ?1, ?1)";
    rusqlite::Connection::open(&database)
        .unwrap()
        .execute(old, ["2026-01-02 10:00:00.000 +00:00"])
        .unwrap();
    let front = start_alone(&folder);
    let head = sign_in(&front);
    every_area_answers(&front, &head);
    // The daily clean-up comes by itself.
    let deadline = Instant::now() + Duration::from_secs(60);
    while codes().contains(&"old".to_string()) {
        assert!(Instant::now() < deadline, "nobody cleans up");
        std::thread::sleep(Duration::from_millis(500));
    }
    let (_, page) = asked(&front, "GET /api/admin/settings", &head);
    let all = page["settings"].as_array().unwrap();
    let kept = all.iter().find(|s| s["key"] == "backupKeep").unwrap();
    assert_eq!(kept["value"], 3);
}

/// What was left to Node in this form, or known to it alone.
fn what_only_node_answered(front: &Front, head: &str) {
    // A TV that pairs: no public address is set, so the code leads to where the TV asked.
    let code = asked(front, "POST /api/auth/device/code", "");
    assert_eq!(code.0, 200, "{code:?}");
    let place = code.1["verificationUrl"].as_str().unwrap();
    assert!(
        place.starts_with("http://localhost/#/verify?code="),
        "{place}"
    );
    // Whoever approves one must be signed in.
    let body = json!({ "userCode": code.1["userCode"] });
    let said = post_json(front, "/api/auth/device/authorize", "", body);
    assert!(said.starts_with("HTTP/1.1 401"), "{said}");

    // The viewer has another page open: it hears of what is saved here.
    let hello = exchange(front.port, &format!("GET {LIVE} HTTP/1.1\r\n"), "");
    let hello: Value = serde_json::from_str(&body_of(&hello)[1..]).unwrap();
    let session = format!("{LIVE}&sid={}", hello["sid"].as_str().unwrap());
    let hear = || {
        let said = exchange(front.port, &format!("GET {session} HTTP/1.1\r\n"), "");
        body_of(&said).to_string()
    };
    let token = head.trim().rsplit(' ').next().unwrap();
    for said in [
        "40".to_string(),
        format!("42[\"join_user_room\",{{\"token\":\"{token}\"}}]"),
    ] {
        exchange(front.port, &format!("POST {session} HTTP/1.1\r\n"), &said);
    }
    hear();

    // A choice of sports.
    let chosen = r#"{"sportsLeagues":["NBA","no such league"]}"#;
    let put = "PUT /api/user/preferences HTTP/1.1\r\nContent-Type: application/json\r\n";
    let said = exchange(front.port, &format!("{put}{head}"), chosen);
    assert!(said.starts_with("HTTP/1.1 200"), "{said}");
    let leagues = &json_body(&said)["preferences"]["sportsLeagues"];
    assert_eq!(leagues, &json!(["nba"]));
    let deadline = Instant::now() + Duration::from_secs(20);
    loop {
        let said = hear();
        if said.contains("preferences_changed") {
            assert!(said.contains(r#""sportsLeagues":["nba"]"#), "{said}");
            break;
        }
        assert!(Instant::now() < deadline, "the other page hears nothing");
    }

    // A category of the admin's own without a title, and one of the provider's, whom nobody can ask.
    let (status, own) = asked(front, "GET /api/v2/movies?category=vcat_1&page=1", head);
    assert_eq!((status, &own["total_items"]), (200, &json!(0)), "{own}");
    let (status, _) = asked(front, "GET /api/v2/movies?category=12&page=1", head);
    assert!(matches!(status, 502 | 503), "{status}");

    // Who asks for a part of a page gets what everybody gets: the whole.
    for path in [
        "/api/v2/provider-key",
        "/api/v2/media-info?ids=5",
        "/api/v2/epg",
        "/api/v2/channels",
        "/api/v2/movies?movieId=5&category=12",
        "/api/v2/movie-link?id=5",
    ] {
        let request = format!("GET {path}");
        let part = format!("Range: bytes=0-1\r\n{head}");
        let (status, whole) = asked(front, &request, head);
        assert_eq!(asked(front, &request, &part), (status, whole), "{path}");
    }

    // The apps know an older server by this.
    let (status, _) = asked(front, "GET /api/v2/from-a-newer-app", head);
    assert_eq!(status, 404);
    // Not JSON, and a body whose length nobody says.
    let bad = "POST /api/auth/login HTTP/1.1\r\nContent-Type: application/json\r\n";
    let said = exchange(front.port, bad, "{");
    assert!(said.starts_with("HTTP/1.1 400"), "{said}");
    let mut stream = connect(front.port);
    let body = r#"{"email":"boss@example.org","password":"wrong"}"#;
    let request = format!(
        "{bad}Host: localhost\r\nConnection: close\r\nTransfer-Encoding: chunked\r\n\r\n{:x}\r\n{body}\r\n0\r\n\r\n",
        body.len()
    );
    stream.write_all(request.as_bytes()).unwrap();
    let mut said = String::new();
    stream.read_to_string(&mut said).unwrap();
    assert!(said.starts_with("HTTP/1.1 401"), "{said}");
}

/// Also one that no route here was asked for.
#[test]
fn a_request_refused_for_its_body_has_its_line_in_the_log() {
    let folder = Folder::new();
    let path = folder.0.join("log.txt");
    let env = [
        ("PORTALCAST_ALONE", "1"),
        ("PORTALCAST_NODE", "there-is-no-node"),
        ("SQLITE_DB_PATH", folder.0.to_str().unwrap()),
        ("JWT_SECRET", ""),
        ("RUST_LEAVE", ""),
    ];
    let front = start_prepared(&env, |_| std::fs::File::create(&path).unwrap().into());
    let bad = "POST /api/auth/login HTTP/1.1\r\nContent-Type: application/json\r\n";
    let said = exchange(front.port, bad, "{");
    assert!(said.starts_with("HTTP/1.1 400"), "{said}");
    let deadline = Instant::now() + Duration::from_secs(10);
    loop {
        let log = std::fs::read_to_string(&path).unwrap();
        if log.contains("127.0.0.1: POST /api/auth/login --> 400") {
            break;
        }
        assert!(Instant::now() < deadline, "{log}");
        std::thread::sleep(Duration::from_millis(50));
    }
}

/// Straight from an old release with Node, and from the last ones: all that was there is there.
#[test]
fn a_folder_of_a_server_with_node_goes_on_without_it() {
    for version in ["1.0.0", "1.6.1"] {
        let (folder, secret) = left_by(version);
        let begun = Instant::now();
        let mut front = start_alone_with(
            &folder,
            &[
                ("JWT_SECRET", secret.as_str()),
                ("ADMIN_EMAIL", "boss@example.org"),
                ("ADMIN_PASSWORD", "typed-by-the-owner"),
            ],
        );
        measured(version, &front, begun);
        let who = json!({ "email": "boss@example.org", "password": "typed-by-the-owner" });
        let said = post_json(&front, "/api/auth/login", "", who);
        assert!(said.starts_with("HTTP/1.1 200"), "{version}: {said}");
        let token = json_body(&said)["accessToken"].clone();
        let head = format!("Authorization: Bearer {}\r\n", token.as_str().unwrap());
        every_area_answers(&front, &head);
        let (_, profiles) = asked(&front, "GET /api/profiles", &head);
        let profiles = profiles.to_string();
        assert!(
            profiles.contains("portal-one.invalid"),
            "{version}: {profiles}"
        );
        assert!(
            !profiles.contains("word-one"),
            "{version}: the password shows"
        );
        assert!(stop(&mut front), "{version}: it ends well");
        // The way back: the file as Node left it.
        let copies = std::fs::read_dir(folder.0.join("backups")).unwrap();
        let mut copies = copies.map(|copy| copy.unwrap().file_name());
        let is_copy =
            |name: std::ffi::OsString| name.to_string_lossy().starts_with("portalcast-before-");
        assert!(copies.any(is_copy), "{version}: no copy");
    }
}

/// For a copy of a real data folder, by hand: `PORTALCAST_MEASURE_DATA` names it, and `PORTALCAST_MEASURE_SECONDS` how
/// long the server is watched. Without it a new install is measured for a moment.
#[test]
fn what_a_server_without_node_takes() {
    let given = std::env::var_os("PORTALCAST_MEASURE_DATA");
    let seconds = std::env::var("PORTALCAST_MEASURE_SECONDS");
    let seconds: u64 = seconds.map_or(1, |text| text.parse().unwrap());
    let own = Folder::new();
    let folder = given.map_or(own.0.clone(), std::path::PathBuf::from);
    let begun = Instant::now();
    // `Folder` would remove the copy.
    let folder = std::mem::ManuallyDrop::new(Folder(folder));
    // The secret of the folder counts, so nothing is set.
    let mut front = start_alone(&folder);
    measured("at the start", &front, begun);
    std::thread::sleep(Duration::from_secs(seconds));
    measured("after a while", &front, begun);
    let begun = Instant::now();
    assert!(stop(&mut front), "it ends well");
    eprintln!("measured: the stop: {} ms", begun.elapsed().as_millis());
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
