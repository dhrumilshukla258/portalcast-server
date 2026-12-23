//! A TV from its pairing code to the pages it reads and what it writes.

use super::*;

#[test]
fn a_tv_gets_its_pairing_code_here() {
    let mut bytes = [0u8; 24];
    getrandom::fill(&mut bytes).unwrap();
    let secret: String = bytes.iter().map(|b| format!("{b:02x}")).collect();
    let front = start_with(&[
        ("JWT_SECRET", secret.as_str()),
        ("PUBLIC_BASE_URL", "https://tv.example.org/"),
    ]);
    assert_eq!(
        json_body(&exchange(front.port, "GET /test/stamp HTTP/1.1\r\n", ""))["status"],
        204
    );
    // As the TV app sends it: no body, no content type.
    let got = exchange(
        front.port,
        "POST /api/auth/device/code HTTP/1.1\r\nContent-Length: 0\r\n",
        "",
    );
    assert!(
        got.starts_with("HTTP/1.1 200") && !got.contains("x-from: fake-node"),
        "{got}"
    );
    let answer = json_body(&got);
    let code = answer["userCode"].as_str().unwrap();
    assert_eq!(
        answer["verificationUrl"],
        format!("https://tv.example.org/#/verify?code={code}")
    );
    assert_eq!(answer["expiresIn"], 300);
    let conn = rusqlite::Connection::open(front.data.join("database.db")).unwrap();
    let (stored, status): (String, String) = conn
        .query_row(
            "SELECT userCode, status FROM device_codes WHERE deviceCode = ?1",
            [answer["deviceCode"].as_str().unwrap()],
            |r| Ok((r.get(0)?, r.get(1)?)),
        )
        .unwrap();
    assert_eq!(
        (stored, status.as_str()),
        (code.replace('-', ""), "pending")
    );
    // The TV's next poll is answered here too.
    let poll = exchange(
        front.port,
        "POST /api/auth/device/poll HTTP/1.1\r\nContent-Type: application/json\r\n",
        &format!(
            r#"{{"deviceCode":"{}"}}"#,
            answer["deviceCode"].as_str().unwrap()
        ),
    );
    assert_eq!(json_body(&poll), serde_json::json!({ "status": "pending" }));
    // A signed-in viewer approves it here, and the TV's
    // next poll gets its tokens.
    let approve = |authorization: &str| {
        exchange(
            front.port,
            &format!(
                "POST /api/auth/device/authorize HTTP/1.1\r\nContent-Type: application/json\r\n{authorization}"
            ),
            &format!(r#"{{"userCode":"{}"}}"#, code.to_lowercase()),
        )
    };
    // Without a valid token: Node answers.
    assert!(approve("").contains("x-from: fake-node"));
    conn.execute_batch("INSERT INTO users (id, email, role, isActive, createdAt, updatedAt) VALUES (1, 'a@example.com', 'user', 1, '', '');").unwrap();
    let exp = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .unwrap()
        .as_secs()
        + 600;
    let access = token(
        &secret,
        &format!(r#"{{"userId":1,"role":"user","exp":{exp}}}"#),
    );
    let approved = approve(&format!("Authorization: Bearer {access}\r\n"));
    assert!(
        approved.starts_with("HTTP/1.1 200") && !approved.contains("x-from: fake-node"),
        "{approved}"
    );
    assert!(
        approved.contains("x-home-version: boot.7.0.0.1.2.5.0.1.0.20426.1.c"),
        "{approved}"
    );
    assert_eq!(json_body(&approved)["success"], true);
    let poll = exchange(
        front.port,
        "POST /api/auth/device/poll HTTP/1.1\r\nContent-Type: application/json\r\n",
        &format!(
            r#"{{"deviceCode":"{}"}}"#,
            answer["deviceCode"].as_str().unwrap()
        ),
    );
    let polled = json_body(&poll);
    assert_eq!(polled["status"], "authorized", "{poll}");
    assert!(polled["accessToken"].is_string(), "{poll}");
    // Their profile is answered here too (GET), with their own Home version.
    conn.execute_batch(
        r#"UPDATE users SET name = 'A', preferences = '{"b":1,"2":[1]}' WHERE id = 1;"#,
    )
    .unwrap();
    let profile = exchange(
        front.port,
        &format!("GET /api/user/profile HTTP/1.1\r\nAuthorization: Bearer {access}\r\n"),
        "",
    );
    assert!(
        profile.starts_with("HTTP/1.1 200") && !profile.contains("x-from: fake-node"),
        "{profile}"
    );
    assert!(
        profile.contains("x-home-version: boot.7.0.0.1.2.5.0.1.0.20426.1.c"),
        "{profile}"
    );
    assert!(profile.contains("cache-control: no-cache"), "{profile}");
    assert_eq!(
        profile.split_once("\r\n\r\n").unwrap().1,
        r#"{"id":1,"email":"a@example.com","name":"A","role":"user","avatarUrl":null,"preferences":{"2":[1],"b":1}}"#
    );
    // The Movies category list: answered here with Node's caching, and a 304 when unchanged.
    conn.execute_batch(
        "INSERT INTO config_profiles (id, name, isActive, createdAt, updatedAt) VALUES (1, 'P', 1, '', '');
         INSERT INTO genres (id, title, number, alias, censored, type, profileId, createdAt, updatedAt) VALUES ('1_movie_5', 'Action', 1, 'action', 0, 'movie', 1, 'c', 'u');",
    )
    .unwrap();
    let groups = exchange(
        front.port,
        &format!("GET /api/v2/movie-groups HTTP/1.1\r\nAuthorization: Bearer {access}\r\n"),
        "",
    );
    assert!(
        groups.starts_with("HTTP/1.1 200") && !groups.contains("x-from: fake-node"),
        "{groups}"
    );
    assert!(
        groups.contains("cache-control: private, max-age=600, must-revalidate"),
        "{groups}"
    );
    assert!(
        groups.ends_with(r#""data":[{"id":"5","title":"Action","number":1,"alias":"action","censored":0,"type":"movie","profileId":1,"createdAt":"c","updatedAt":"u"}],"errors":false,"isPortal":true}"#),
        "{groups}"
    );
    let etag = groups
        .lines()
        .find_map(|l| l.strip_prefix("etag: "))
        .unwrap()
        .to_string();
    let unchanged = exchange(
        front.port,
        &format!(
            "GET /api/v2/movie-groups HTTP/1.1\r\nAuthorization: Bearer {access}\r\nIf-None-Match: {etag}\r\n"
        ),
        "",
    );
    assert!(unchanged.starts_with("HTTP/1.1 304"), "{unchanged}");
    // No categories yet: the refresh is asked for.
    let none = exchange(
        front.port,
        &format!("GET /api/v2/series-groups HTTP/1.1\r\nAuthorization: Bearer {access}\r\n"),
        "",
    );
    assert!(none.starts_with("HTTP/1.1 302"), "{none}");
    assert!(
        none.contains("location: /api/v2/refresh-series-groups"),
        "{none}"
    );
    // The Live TV groups: a bare list, cached the same way, with `?all=true` too.
    conn.execute_batch(
        "INSERT INTO genres (id, title, number, alias, censored, type, profileId, createdAt, updatedAt) VALUES ('1_channel_3', 'News', 2, 'news', 0, 'channel', 1, 'c', 'u');",
    )
    .unwrap();
    let live = exchange(
        front.port,
        &format!("GET /api/v2/groups HTTP/1.1\r\nAuthorization: Bearer {access}\r\n"),
        "",
    );
    assert!(
        live.starts_with("HTTP/1.1 200") && !live.contains("x-from: fake-node"),
        "{live}"
    );
    assert!(
        live.contains("cache-control: private, max-age=600, must-revalidate"),
        "{live}"
    );
    assert!(
        live.ends_with(r#"[{"id":"3","title":"News","number":2,"alias":"news","censored":0,"type":"channel","profileId":1,"createdAt":"c","updatedAt":"u"}]"#),
        "{live}"
    );
    let all = exchange(
        front.port,
        &format!("GET /api/v2/groups?all=true HTTP/1.1\r\nAuthorization: Bearer {access}\r\n"),
        "",
    );
    assert!(
        all.starts_with("HTTP/1.1 200") && !all.contains("x-from: fake-node"),
        "{all}"
    );
    // "All Series": from Node's snapshot file once it is there; a search stays with Node.
    conn.execute_batch(
        "CREATE TABLE catalog_changes (seq INTEGER PRIMARY KEY AUTOINCREMENT, tbl TEXT NOT NULL, key TEXT NOT NULL, at INTEGER NOT NULL, UNIQUE (tbl, key));
         INSERT INTO genres (id, title, number, alias, censored, type, profileId, createdAt, updatedAt) VALUES ('1_series_20', 'Drama', 1, 'drama', 0, 'series', 1, 'c', 'u');",
    )
    .unwrap();
    let ask = |query: &str| {
        exchange(
            front.port,
            &format!("GET /api/v2/series?{query} HTTP/1.1\r\nAuthorization: Bearer {access}\r\n"),
            "",
        )
    };
    let before = ask("category=*&page=2");
    assert!(before.contains("x-from: fake-node"), "{before}");
    let recorded =
        std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("rust/tests/cases/catalog-route");
    std::fs::create_dir_all(front.data.join("catalog")).unwrap();
    for file in std::fs::read_dir(recorded).unwrap().flatten() {
        std::fs::copy(
            file.path(),
            front.data.join("catalog").join(file.file_name()),
        )
        .unwrap();
    }
    let deadline = Instant::now() + Duration::from_secs(20);
    let mut series = ask("category=*&page=2");
    while series.contains("x-from: fake-node") && Instant::now() < deadline {
        std::thread::sleep(Duration::from_millis(200));
        series = ask("category=*&page=2");
    }
    assert!(!series.contains("x-from: fake-node"), "{series}");
    assert!(
        series.contains("cache-control: private, max-age=60, must-revalidate"),
        "{series}"
    );
    let page = json_body(&series);
    assert_eq!(page["total_items"], 16, "{series}");
    assert_eq!(page["data"][0]["name"], "Show 115", "{series}");
    assert!(
        page["data"][0]["screenshot_uri"]
            .as_str()
            .unwrap()
            .starts_with("https://tv.example.org/api/images/proxy?"),
        "{series}"
    );
    let year = ask("category=*&page=2&v=boot.7.0.0.1");
    assert!(
        year.contains("cache-control: private, max-age=31536000, immutable"),
        "{year}"
    );
    let search = ask("category=*&search=show%20103");
    assert!(!search.contains("x-from: fake-node"), "{search}");
    assert_eq!(
        json_body(&search)["data"][0]["name"],
        "Show 103",
        "{search}"
    );
    let season = ask("category=*&movieId=101");
    assert!(season.contains("x-from: fake-node"), "{season}");
    // A title's details come from the database, not from Node.
    conn.execute_batch(
        "INSERT INTO content_meta (id, type, tagline, runtime, createdAt, updatedAt) VALUES ('movie_7', 'movie', 'A line', 95, 'c', 'u');",
    )
    .unwrap();
    let details = |query: &str| {
        exchange(
            front.port,
            &format!(
                "GET /api/v2/discover/details?{query} HTTP/1.1\r\nAuthorization: Bearer {access}\r\n"
            ),
            "",
        )
    };
    let found = details("id=movie_7");
    assert!(!found.contains("x-from: fake-node"), "{found}");
    assert!(
        found.contains("cache-control: private, max-age=600, must-revalidate"),
        "{found}"
    );
    let title = json_body(&found);
    assert_eq!(title["id"], "movie_7", "{found}");
    assert_eq!(title["tagline"], "A line", "{found}");
    assert_eq!(title["runtime"], 95, "{found}");
    let unknown = details("type=series&raw=404");
    assert!(unknown.starts_with("HTTP/1.1 404"), "{unknown}");
    assert!(!unknown.contains("x-from: fake-node"), "{unknown}");
    let bad = details("id=bad");
    assert!(bad.contains("x-from: fake-node"), "{bad}");
    // Discover: answered here once its index is made, in the background.
    let signed = |method: &str, path: &str| {
        exchange(
            front.port,
            &format!("{method} {path} HTTP/1.1\r\nAuthorization: Bearer {access}\r\n"),
            "",
        )
    };
    let deadline = Instant::now() + Duration::from_secs(20);
    let mut browse = signed("GET", "/api/v2/discover/browse?page=1");
    while browse.contains("x-from: fake-node") && Instant::now() < deadline {
        std::thread::sleep(Duration::from_millis(200));
        browse = signed("GET", "/api/v2/discover/browse?page=1");
    }
    assert!(!browse.contains("x-from: fake-node"), "{browse}");
    assert!(browse.contains("max-age=60, must-revalidate"), "{browse}");
    assert!(json_body(&browse)["data"].is_array(), "{browse}");
    // My List: added, listed (never kept by the app), removed.
    let add = signed("PUT", "/api/user/list/movie_7");
    assert_eq!(json_body(&add)["added"], true, "{add}");
    let ids = signed("GET", "/api/user/list/ids");
    assert_eq!(json_body(&ids)["ids"][0], "movie_7", "{ids}");
    assert!(ids.contains("cache-control: private, no-store"), "{ids}");
    let gone = signed("DELETE", "/api/user/list/movie_7");
    assert_eq!(json_body(&gone)["removed"], true, "{gone}");
    let bad = signed("PUT", "/api/user/list/nothing");
    assert!(bad.contains("x-from: fake-node"), "{bad}");
    // Home: its online lists are asked for here; without a TMDB key there are none, and the rest stands.
    let home = signed("GET", "/api/v2/home");
    assert!(!home.contains("x-from: fake-node"), "{home}");
    assert!(json_body(&home)["rows"].is_array(), "{home}");
    // Watch progress: Node's while its stamp has no parts, then written here, and the answer
    // already carries the viewer's new Home version.
    let save = || {
        exchange(
            front.port,
            &format!(
                "PUT /api/user/progress HTTP/1.1\r\nAuthorization: Bearer {access}\r\nContent-Type: application/json\r\nX-Portalcast-Call: forged\r\n"
            ),
            r#"{"mediaId":"movie_7","progress":12,"completed":false,"meta":{"type":"movie","progressPercent":30}}"#,
        )
    };
    let older = save();
    assert!(older.contains("x-from: fake-node"), "{older}");
    assert_eq!(
        json_body(&exchange(
            front.port,
            "GET /test/stamp-parts HTTP/1.1\r\n",
            ""
        ))["status"],
        204
    );
    let saved = save();
    assert!(
        saved.starts_with("HTTP/1.1 200") && !saved.contains("x-from: fake-node"),
        "{saved}"
    );
    assert!(
        saved.contains("x-home-version: boot.7.0.0.1.2.6."),
        "{saved}"
    );
    let rows: i64 = conn
        .query_row(
            "SELECT COUNT(*) FROM user_progress WHERE userId = 1 AND mediaId = 'movie_7'",
            [],
            |r| r.get(0),
        )
        .unwrap();
    assert_eq!(rows, 1);
    // With a query, or signed out: Node.
    let odd = exchange(
        front.port,
        &format!("GET /api/user/profile?x=1 HTTP/1.1\r\nAuthorization: Bearer {access}\r\n"),
        "",
    );
    assert!(odd.contains("x-from: fake-node"), "{odd}");
    // The same code again: already used.
    let again = approve(&format!("Authorization: Bearer {access}\r\n"));
    assert!(again.starts_with("HTTP/1.1 400"), "{again}");
    // A body that is not JSON goes to Node.
    let odd = exchange(
        front.port,
        "POST /api/auth/device/code HTTP/1.1\r\nContent-Type: text/plain\r\n",
        "hello",
    );
    assert!(odd.contains("x-from: fake-node"), "{odd}");
}
