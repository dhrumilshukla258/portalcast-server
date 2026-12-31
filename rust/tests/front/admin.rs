//! The Admin pages: settings, accounts, jobs, security, the figures, broken streams, titles.

use super::*;

/// An admin (account 1), somebody who is none (2), and the header for each user or token.
fn with_accounts(front: &Front) {
    let conn = rusqlite::Connection::open(front.data.join("database.db")).unwrap();
    conn.execute_batch(
        "INSERT INTO users (id, email, name, role, isActive, createdAt, updatedAt) VALUES
           (1, 'a@example.com', 'A', 'admin', 1, '', ''), (2, 'u@example.com', 'U', 'user', 1, '', '');",
    )
    .unwrap();
}

/// `named`: what the token says of its user, with the comma after it.
fn as_admin(secret: &str, named: &str) -> String {
    let now = std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH);
    let exp = now.unwrap().as_secs() + 3600;
    let token = token(secret, &format!(r#"{{{named}"role":"admin","exp":{exp}}}"#));
    format!("Authorization: Bearer {token}\r\nContent-Type: application/json\r\n")
}

/// The status and JSON of an answer made here.
fn asked_here(front: &Front, request: &str, head: &str, body: &str) -> (u16, serde_json::Value) {
    let answer = exchange(front.port, &format!("{request} HTTP/1.1\r\n{head}"), body);
    assert!(!answer.contains("x-from: fake-node"), "{request}: {answer}");
    (answer[9..12].parse().unwrap(), json_body(&answer))
}

#[test]
fn admin_settings_and_accounts_are_answered_here() {
    let secret = random_text();
    let front = start_with(&[("JWT_SECRET", secret.as_str())]);
    stamped(&front);
    with_accounts(&front);
    let admin = as_admin(&secret, r#""userId":1,"#);
    let page = "/api/admin/settings";

    // A saved setting: Node has heard of it when the answer is there, and it counts here at once.
    let (status, said) = asked_here(
        &front,
        &format!("PUT {page}/trustedProxies"),
        &admin,
        r#"{"value":"private"}"#,
    );
    assert_eq!(status, 200, "{said}");
    let told = json_body(&exchange(
        front.port,
        "GET /test/setting-saved HTTP/1.1\r\n",
        "",
    ));
    assert_eq!(told["key"], "trustedProxies");
    let (_, bans) = asked_here(&front, "GET /api/admin/security/summary", &admin, "");
    assert_eq!(bans["autoBan"]["trustedProxiesConfigured"], true);
    // Both programs' jobs are one list.
    let (_, jobs) = asked_here(&front, "GET /api/admin/jobs", &admin, "");
    assert!(
        jobs["items"]
            .as_array()
            .unwrap()
            .iter()
            .any(|job| job["name"] == "sports"),
        "{jobs}"
    );

    // The recovery password's token names nobody; one that names something odd is nobody's.
    let recovery = as_admin(&secret, "");
    assert_eq!(
        asked_here(&front, &format!("GET {page}"), &recovery, "").0,
        200
    );
    for odd in [r#""userId":"1","#, r#""userId":null,"#] {
        let odd = as_admin(&secret, odd);
        assert_eq!(asked_here(&front, &format!("GET {page}"), &odd, "").0, 403);
    }

    // Accounts: one that is switched off is refused at once, though the gate has just seen it.
    let user = as_admin(&secret, r#""userId":2,"#);
    let profile = format!("GET /api/user/profile HTTP/1.1\r\n{user}");
    assert!(exchange(front.port, &profile, "").starts_with("HTTP/1.1 200"));
    let (status, said) = asked_here(
        &front,
        "PUT /api/admin/users/2",
        &admin,
        r#"{"isActive":false}"#,
    );
    assert_eq!(status, 200, "{said}");
    assert!(exchange(front.port, &profile, "").contains("x-portalcast-access\":\"unauthorized"));
    // A body without a length is read here, and nobody switches themselves off: Rust answers, not Node.
    let chunked = |path: &str, size: &str, body: &str| {
        let mut stream = connect(front.port);
        write!(stream, "PUT {path} HTTP/1.1\r\nHost: localhost\r\nConnection: close\r\n{admin}Transfer-Encoding: chunked\r\n\r\n{size}\r\n{body}\r\n0\r\n\r\n").unwrap();
        let mut answer = String::new();
        stream.read_to_string(&mut answer).unwrap();
        assert!(!answer.contains("x-from: fake-node"), "{answer}");
        answer
    };
    let answer = chunked("/api/admin/users/1", "12", r#"{"isActive":false}"#);
    assert!(
        answer.starts_with("HTTP/1.1 400")
            && answer.contains("You cannot disable your own account"),
        "{answer}"
    );
    let answer = chunked("/api/admin/users/2", "c", r#"{"name":"B"}"#.trim_end());
    assert!(answer.starts_with("HTTP/1.1 200"), "{answer}");
    // A delete with a body that is not JSON does nothing, as in Node.
    let (status, said) = asked_here(&front, "DELETE /api/admin/users/2", &admin, "{nope");
    assert_eq!(status, 400, "{said}");
    // Titles and categories: Node drops its copies before the answer is there.
    let hide = r#"{"display_name":"A film","hidden":true}"#;
    let (status, said) = asked_here(&front, "PUT /api/admin/items/movie/7", &admin, hide);
    assert_eq!(status, 200, "{said}");
    let told = json_body(&exchange(
        front.port,
        "GET /test/overrides HTTP/1.1\r\n",
        "",
    ));
    assert_eq!(told["changes"], 1);
    // The figures are Node's, and what this does not read.
    for request in [
        "GET /api/admin/stats",
        "GET /api/admin/overview",
        "PATCH /api/admin/users/2",
    ] {
        let answer = exchange(front.port, &format!("{request} HTTP/1.1\r\n{admin}"), "");
        assert!(answer.contains("x-from: fake-node"), "{request}: {answer}");
    }
}

#[test]
fn admin_areas_can_be_left_to_node() {
    let secret = random_text();
    let leave = ("RUST_LEAVE", "settings,users,content,downloads");
    // Also where Rust asks the provider: that takes no Admin page along.
    for side in ["node", "rust"] {
        let provider = ("PORTALCAST_PROVIDER", side);
        let front = start_with(&[("JWT_SECRET", secret.as_str()), leave, provider]);
        stamped(&front);
        with_accounts(&front);
        let admin = as_admin(&secret, r#""userId":1,"#);
        for path in ["settings", "jobs", "users", "genres", "stream-failures"] {
            let answer = exchange(
                front.port,
                &format!("GET /api/admin/{path} HTTP/1.1\r\n{admin}"),
                "",
            );
            assert!(
                answer.contains("x-from: fake-node"),
                "{side}, {path}: {answer}"
            );
        }
    }
}

/// Somebody who is switched off does not go on watching or loading what they had open, nor with the link later.
#[test]
fn what_is_open_ends_with_the_account() {
    let secret = random_text();
    let front = start_with(&[("JWT_SECRET", secret.as_str())]);
    stamped(&front);
    with_accounts(&front);
    let admin = as_admin(&secret, r#""userId":1,"#);
    let (port, gone) = super::provider::provider_of_files();
    let link = super::provider::download_link_of("u@example.com", &front, port, "long.mp4");
    let mut app = connect(front.port);
    write!(app, "GET {link} HTTP/1.1\r\nHost: localhost\r\n\r\n").unwrap();
    app.read_exact(&mut [0; 64 * 1024]).unwrap();
    // Another name is no reason; and the app has stopped reading when it happens.
    let user = "PUT /api/admin/users/2";
    assert_eq!(asked_here(&front, user, &admin, r#"{"name":"B"}"#).0, 200);
    assert!(gone.recv_timeout(Duration::from_millis(200)).is_err());
    let (status, said) = asked_here(&front, user, &admin, r#"{"isActive":false}"#);
    assert_eq!(status, 200, "{said}");
    gone.recv_timeout(Duration::from_secs(10))
        .expect("the provider's connection ends with the account");
    let told = json_body(&exchange(
        front.port,
        "GET /test/viewer-ended HTTP/1.1\r\n",
        "",
    ));
    let names = serde_json::json!(["u@example.com", "user:2"]);
    assert_eq!(told["viewers"], names, "{told}");
    let again = exchange(front.port, &format!("GET {link} HTTP/1.1\r\n"), "");
    assert!(again.starts_with("HTTP/1.1 401"), "{again}");
}

/// A new password by a reset link, and an admin who signs somebody out everywhere: the links made until then are none.
#[test]
fn stream_links_end_with_the_sign_ins() {
    let secret = random_text();
    let front = start_with(&[("JWT_SECRET", secret.as_str())]);
    stamped(&front);
    with_accounts(&front);
    let (port, _gone) = super::provider::provider_of_files();
    let status = |link: &str| {
        let answer = exchange(front.port, &format!("GET {link} HTTP/1.1\r\n"), "");
        answer[9..12].parse::<u16>().unwrap()
    };
    let link_of = |viewer: &str| {
        let link = super::provider::download_link_of(viewer, &front, port, "film.mp4");
        assert_eq!(status(&link), 200);
        link
    };
    let reset = {
        use sha2::Digest;
        let hash = sha2::Sha256::digest(b"the letter's token");
        hash.iter().map(|b| format!("{b:02x}")).collect::<String>()
    };
    let conn = rusqlite::Connection::open(front.data.join("database.db")).unwrap();
    conn.execute(
        "UPDATE users SET resetToken = ?1, resetTokenExpires = '2099-01-01 00:00:00.000 +00:00' WHERE id = 2",
        [reset],
    )
    .unwrap();

    let others = link_of("a@example.com");
    let ways = [
        (
            "POST /api/auth/reset-password",
            "Content-Type: application/json\r\n".to_string(),
            r#"{"token":"the letter's token","password":"New-pass1!"}"#,
        ),
        (
            "POST /api/admin/security/sessions/2/revoke",
            as_admin(&secret, r#""userId":1,"#),
            "{}",
        ),
    ];
    for (request, head, body) in ways {
        let links = [link_of("u@example.com"), link_of("user:2")];
        let (answered, said) = asked_here(&front, request, &head, body);
        assert_eq!(answered, 200, "{request}: {said}");
        assert_eq!(links.map(|link| status(&link)), [401, 401], "{request}");
    }
    assert_eq!(status(&others), 200, "nobody else's");
}

/// The hand-overs one after the other, with the owner's settings: at each step the areas so far are answered here and the
/// others by Node, and Node knows of a change of the new one when its answer is there.
#[test]
fn areas_are_handed_over_one_by_one() {
    let secret = random_text();
    let pages = [
        ("settings", "/api/admin/settings"),
        ("users", "/api/admin/users"),
        ("content", "/api/admin/genres?type=movie"),
    ];
    let steps = [
        ("downloads", "settings,users,content"),
        ("settings", "users,content"),
        ("users", "content"),
        ("content", ""),
    ];
    for (area, left) in steps {
        let front = start_with(&[
            ("JWT_SECRET", secret.as_str()),
            ("PORTALCAST_PROVIDER", "rust"),
            ("PORTALCAST_M3U", ""),
            ("PORTALCAST_FIGURES", ""),
            ("RUST_LEAVE", left),
        ]);
        stamped(&front);
        with_accounts(&front);
        let admin = as_admin(&secret, r#""userId":1,"#);
        for (name, page) in pages {
            let answer = exchange(front.port, &format!("GET {page} HTTP/1.1\r\n{admin}"), "");
            let is_nodes = answer.contains("x-from: fake-node");
            assert_eq!(is_nodes, left.contains(name), "without {left}: {answer}");
        }
        let told = |what: &str| {
            let ask = format!("GET /test/{what} HTTP/1.1\r\n");
            json_body(&exchange(front.port, &ask, ""))
        };
        match area {
            "settings" => {
                let page = "PUT /api/admin/settings/logLevel";
                let (status, said) = asked_here(&front, page, &admin, r#"{"value":"warn"}"#);
                assert_eq!(status, 200, "{said}");
                assert_eq!(told("setting-saved")["key"], "logLevel");
            }
            "users" => {
                let database = front.data.join("database.db");
                let conn = rusqlite::Connection::open(database).unwrap();
                conn.execute_batch(
                    "INSERT INTO user_progress (userId, profileId, mediaId, progress, completed, meta, createdAt, updatedAt) VALUES
                       (2, 1, '7', 60, 1, '{}', '2026-12-22 10:00:00.000 +00:00', '2026-12-22 10:00:00.000 +00:00');",
                )
                .unwrap();
                let page = "DELETE /api/admin/users/2";
                let (status, said) = asked_here(&front, page, &admin, "");
                assert_eq!(status, 200, "{said}");
                let told = told("viewer-changed");
                assert_eq!(told["watched"], 1, "{told}");
                assert_eq!(told["own"], serde_json::json!({ "2:1": 1 }));
            }
            "content" => {
                let page = "PUT /api/admin/genres/movie/5";
                let (status, said) = asked_here(&front, page, &admin, r#"{"hidden":true}"#);
                assert_eq!(status, 200, "{said}");
                assert_eq!(told("overrides")["changes"], 1);
            }
            _ => {
                let (port, _gone) = super::provider::provider_of_files();
                let link = super::provider::download_link(&front, port, "film.mp4");
                let answer = exchange(front.port, &format!("GET {link} HTTP/1.1\r\n"), "");
                assert!(answer.starts_with("HTTP/1.1 200"), "{answer}");
                assert!(!answer.contains("x-from: fake-node"), "{answer}");
            }
        }
    }
}

#[test]
fn admins_figures_are_kept_here_when_asked_for() {
    let secret = random_text();
    let front = start_with(&[
        ("JWT_SECRET", secret.as_str()),
        ("PORTALCAST_PROVIDER", "rust"),
        ("PORTALCAST_M3U", "rust"),
        ("PORTALCAST_FIGURES", "rust"),
    ]);
    stamped(&front);
    with_accounts(&front);
    let admin = as_admin(&secret, r#""userId":1,"#);
    // What Node streams itself is among those who watch.
    let said = json_body(&exchange(front.port, "GET /test/figures HTTP/1.1\r\n", ""));
    assert_eq!(said["side"], "rust");
    assert_eq!(said["noted"], 204);
    assert_eq!(said["health"]["iptv"], "offline", "no profile yet: {said}");
    let (_, streams) = asked_here(&front, "GET /api/admin/streams", &admin, "");
    assert_eq!(streams["sessions"][0]["label"], "A film", "{streams}");
    let (_, stats) = asked_here(&front, "GET /api/admin/stats", &admin, "");
    assert_eq!(stats["activeStreams"], 1);
    let (status, page) = asked_here(&front, "GET /api/admin/overview", &admin, "");
    assert_eq!(status, 200, "{page}");
    assert_eq!(page["watching"][0]["title"], "A film");
    assert_eq!(page["needs"]["iptvOffline"], true);
}

/// The settings of the owner's server: Rust asks portals but no playlists, and Node answers Admin's overview. The
/// notices are collected and mailed here all the same, and Node gets them for its page.
#[test]
fn the_owner_is_told_where_node_answers_admin() {
    let secret = random_text();
    let (relay, letters) = mail_relay();
    let front = start_with(&[
        ("JWT_SECRET", secret.as_str()),
        ("PORTALCAST_PROVIDER", "rust"),
        ("PORTALCAST_M3U", ""),
        ("PORTALCAST_FIGURES", ""),
        ("RUST_LEAVE", "settings,users,content,downloads"),
        ("PORTALCAST_TEST_NOTICES_MS", "50"),
        ("ADMIN_EMAIL", "boss@example.org"),
        ("SMTP_HOST", "127.0.0.1"),
        ("SMTP_PORT", relay.as_str()),
        ("SMTP_USER", ""),
        ("SMTP_PASS", ""),
        ("SMTP_FROM", "tv@example.org"),
    ]);
    stamped(&front);
    with_accounts(&front);
    let conn = rusqlite::Connection::open(front.data.join("database.db")).unwrap();
    let playlist = r#"{"providerType":"m3u","m3uUrl":"http://list.invalid/a"}"#;
    conn.execute(
        "INSERT INTO config_profiles (id, name, config, isActive, createdAt, updatedAt) VALUES (1, 'P', ?1, 1, '', '')",
        [playlist],
    )
    .unwrap();
    let get = |path: &str| {
        let answer = exchange(front.port, &format!("GET {path} HTTP/1.1\r\n"), "");
        json_body(&answer)
    };
    let took = get("/test/provider");
    assert_eq!(took["took"]["text"], r#"{"now":"node","ok":true}"#);
    let overview = format!(
        "GET /api/admin/overview HTTP/1.1\r\n{}",
        as_admin(&secret, r#""userId":1,"#)
    );
    let answer = exchange(front.port, &overview, "");
    assert!(answer.contains("x-from: fake-node"), "{answer}");

    // Away for seven hours: that is mailed.
    let now = std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH);
    let since = now.unwrap().as_millis() - 7 * 3_600_000;
    let deadline = Instant::now() + Duration::from_secs(20);
    loop {
        let said = get(&format!("/test/notices?away={since}"));
        assert_eq!(said["told"], 204, "{said}");
        let shown = said["shown"].as_array().unwrap();
        if let Some(notice) = shown.iter().find(|notice| notice["id"] == "provider") {
            assert_eq!(notice["what"], "The provider does not answer");
            assert!(notice["toDo"].as_str().unwrap().contains("internet"));
            break;
        }
        assert!(Instant::now() < deadline, "{said}");
        std::thread::sleep(Duration::from_millis(50));
    }
    // One mail, however often it is looked at (this machine may have matters of its own).
    let of_provider = |letter: &str| letter.contains("The provider does not answer");
    let mut count = usize::from(of_provider(&next_letter(&letters)));
    while let Ok(letter) = letters.recv_timeout(Duration::from_secs(1)) {
        count += usize::from(of_provider(&letter));
    }
    assert_eq!(count, 1);
    // It is over once Node says so.
    let deadline = Instant::now() + Duration::from_secs(20);
    while !get("/test/notices?away=")["shown"]
        .as_array()
        .unwrap()
        .iter()
        .all(|notice| notice["id"] != "provider")
    {
        assert!(Instant::now() < deadline);
        std::thread::sleep(Duration::from_millis(50));
    }
}

#[test]
fn broken_streams_are_written_and_shown_here_where_the_provider_is() {
    let secret = random_text();
    let provider = [("PORTALCAST_PROVIDER", "rust"), ("PORTALCAST_M3U", "rust")];
    let front = start_with(&[("JWT_SECRET", secret.as_str()), provider[0], provider[1]]);
    stamped(&front);
    with_accounts(&front);
    let admin = as_admin(&secret, r#""userId":1,"#);
    // A film of Node's failed: the row is written here, soon.
    let said = json_body(&exchange(front.port, "GET /test/failure HTTP/1.1\r\n", ""));
    assert_eq!(said["side"], "rust");
    assert_eq!(said["told"], 204);
    let page = "/api/admin/stream-failures";
    let deadline = Instant::now() + Duration::from_secs(10);
    let item = loop {
        let (status, said) = asked_here(&front, &format!("GET {page}?status=all"), &admin, "");
        assert_eq!(status, 200, "{said}");
        if let Some(item) = said["items"].get(0) {
            break item.clone();
        }
        assert!(Instant::now() < deadline, "no row was written");
        std::thread::sleep(Duration::from_millis(50));
    };
    assert_eq!(item["title"], "A film");
    assert_eq!(
        item["strikes"], 0,
        "nobody asks the provider yet: it says nothing of the film"
    );
    // Hidden by this, and shown again: Node hears of it before the answer is there.
    let conn = rusqlite::Connection::open(front.data.join("database.db")).unwrap();
    conn.execute_batch("UPDATE stream_failures SET autoHidden = 1")
        .unwrap();
    let row = format!("{page}/{}", item["id"]);
    let (status, said) = asked_here(&front, &format!("POST {row}/unhide"), &admin, "");
    assert_eq!(status, 200, "{said}");
    assert_eq!(said["item"]["autoHidden"], false);
    let told = json_body(&exchange(
        front.port,
        "GET /test/overrides HTTP/1.1\r\n",
        "",
    ));
    assert_eq!(told["changes"], 1);
    let (_, said) = asked_here(&front, &format!("DELETE {row}"), &admin, "");
    assert_eq!(said["item"]["dismissed"], true);
    // What this cannot give exactly is Node's to answer.
    conn.execute_batch("UPDATE stream_failures SET lastFailedAt = 'odd'")
        .unwrap();
    let answer = exchange(
        front.port,
        &format!("GET {page}?status=all HTTP/1.1\r\n{admin}"),
        "",
    );
    assert!(answer.contains("x-from: fake-node"), "{answer}");
}

/// The area `profiles`: a profile made and taken here, and the area where it is not on.
#[test]
fn profiles_are_changed_here_where_the_lists_are() {
    let secret = random_text();
    let lists = [
        ("JWT_SECRET", secret.as_str()),
        ("PORTALCAST_PROVIDER", "rust"),
        ("PORTALCAST_M3U", "rust"),
        ("PORTALCAST_LISTS", "rust"),
    ];
    let front = start_with(&lists);
    stamped(&front);
    with_accounts(&front);
    let admin = as_admin(&secret, r#""userId":1,"#);
    let own = random_text();
    let config = serde_json::json!({
        "providerType": "xtream", "hostname": "portal.invalid", "port": 80, "https": false,
        "username": "anna", "password": own,
    });
    let body = serde_json::json!({ "name": "Second", "config": config }).to_string();
    let (status, made) = asked_here(&front, "POST /api/profiles", &admin, &body);
    assert_eq!(status, 201, "{made}");
    assert!(!made.to_string().contains(&own), "a password is not shown");
    let activate = format!("POST /api/profiles/{}/activate", made["id"]);

    // Not before Node has said how the internet is reached and what a profile has by default.
    assert_eq!(asked_here(&front, &activate, &admin, "").0, 503);
    let get = |path: &str| {
        json_body(&exchange(
            front.port,
            &format!("GET {path} HTTP/1.1\r\n"),
            "",
        ))
    };
    assert_eq!(get("/test/stamp-upstream")["status"], 204);
    assert_eq!(get("/test/provider")["took"]["status"], 200);
    let (status, said) = asked_here(&front, &activate, &admin, "");
    assert_eq!(status, 200, "{said}");
    assert_eq!(said["profile"]["isActive"], true);
    // Node has heard of it when the answer is there.
    let told = get("/test/profile-changes");
    assert_eq!(told, serde_json::json!([{ "missing": false }]));

    // A body without a length is read here as one with it.
    let mut stream = connect(front.port);
    write!(stream, "POST /api/config HTTP/1.1\r\nHost: localhost\r\nConnection: close\r\n{admin}Transfer-Encoding: chunked\r\n\r\n2\r\n{{}}\r\n0\r\n\r\n").unwrap();
    let mut answer = String::new();
    stream.read_to_string(&mut answer).unwrap();
    assert!(
        answer.starts_with("HTTP/1.1 200") && !answer.contains("x-from: fake-node"),
        "{answer}"
    );
    drop(front);

    // Left to Node, or without what it needs: all of it is Node's.
    let left = [&lists[..], &[("RUST_LEAVE", "profiles")]].concat();
    let no_connection = [&lists[..], &[("RUST_LEAVE", "sockets")]].concat();
    for env in [&left[..], &no_connection, &lists[..3]] {
        let front = start_with(env);
        stamped(&front);
        with_accounts(&front);
        for request in [
            "GET /api/profiles",
            "POST /api/profiles/1/activate",
            "GET /api/config",
            "POST /api/clear-cache",
            "GET /api/admin/title-words/1",
        ] {
            let answer = exchange(front.port, &format!("{request} HTTP/1.1\r\n{admin}"), "");
            assert!(answer.contains("x-from: fake-node"), "{request}: {answer}");
        }
    }
}
