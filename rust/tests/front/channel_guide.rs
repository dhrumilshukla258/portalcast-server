//! Which guide a channel shows: chosen in Admin, seen in the guide the apps ask for.

use super::*;

#[test]
fn a_channel_shows_the_guide_an_admin_chose() {
    let secret = random_text();
    let front = start_with(&[("JWT_SECRET", secret.as_str())]);
    stamped(&front);
    let conn = rusqlite::Connection::open(front.data.join("database.db")).unwrap();
    let now = std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH);
    let now = now.unwrap().as_secs();
    let show = |name: &str| serde_json::json!([{ "name": name, "start_timestamp": now - 60, "stop_timestamp": now + 7200 }]);
    let guide = serde_json::json!({ "11": show("A wrong show"), "12": show("The right show") });
    conn.execute_batch(
        "INSERT INTO users (id, email, role, isActive, createdAt, updatedAt) VALUES (1, 'a@example.com', 'admin', 1, '', ''), (2, 'u@example.com', 'user', 1, '', '');
         INSERT INTO config_profiles (id, name, isActive, createdAt, updatedAt) VALUES (1, 'P', 1, '', '');
         INSERT INTO channels (id, name, profileId, createdAt, updatedAt) VALUES ('1_11', 'Eleven', 1, '', ''), ('1_12', 'Twelve', 1, '', '');",
    )
    .unwrap();
    conn.execute(
        "INSERT INTO epg_cache (timestamp, data, profileId, createdAt, updatedAt) VALUES (?1, ?2, 1, '', '')",
        [portalcast_date(0), guide.to_string()],
    )
    .unwrap();
    let signed_in = |user: u8, role: &str| {
        let exp = now + 3600;
        let token = token(
            &secret,
            &format!(r#"{{"userId":{user},"role":"{role}","exp":{exp}}}"#),
        );
        format!("Authorization: Bearer {token}\r\nContent-Type: application/json\r\n")
    };
    let (admin, viewer) = (signed_in(1, "admin"), signed_in(2, "user"));
    // What an app is told for channel 11, and the tag it keeps. The whole guide's: a window's changes with the hour.
    let asks = |path: &str, tag: &str| {
        let head = format!("GET {path} HTTP/1.1\r\n{viewer}If-None-Match: {tag}\r\n");
        let answer = exchange(front.port, &head, "");
        assert!(!answer.contains("x-from: fake-node"), "{answer}");
        let tag = answer.lines().find_map(|line| line.strip_prefix("etag: "));
        let tag = tag.expect("a tag").to_string();
        let name = answer.starts_with("HTTP/1.1 200").then(|| {
            let name = &json_body(&answer)["data"]["11"][0]["name"];
            name.as_str().unwrap_or("nothing").to_string()
        });
        (name, tag)
    };
    let shown = |tag: &str| asks("/api/v2/epg", tag);
    let choose = |head: &str, body: &str| {
        let request = format!("PUT /api/admin/channel-guides/11 HTTP/1.1\r\n{head}");
        exchange(front.port, &request, body)
    };
    let (name, before) = shown("none");
    assert_eq!(name.as_deref(), Some("A wrong show"));
    assert_eq!(shown(&before), (None, before.clone()), "304");

    // Nobody but an admin: anybody else's request is Node's to refuse.
    let other = r#"{"guide":"channel","channel":"12"}"#;
    let answer = choose(&viewer, other);
    assert!(
        answer.contains("x-portalcast-access\":\"forbidden"),
        "{answer}"
    );
    assert_eq!(shown(&before).0, None);

    // The tag an app kept is worth nothing after each change, and good again when it is taken back.
    let answer = choose(&admin, other);
    assert!(answer.starts_with("HTTP/1.1 200"), "{answer}");
    let told = json_body(&exchange(
        front.port,
        "GET /test/overrides HTTP/1.1\r\n",
        "",
    ));
    assert_eq!(told["changes"], 1, "the apps' lists get a new version");
    let (name, chosen) = shown(&before);
    assert_eq!(name.as_deref(), Some("The right show"));
    let (name, _) = asks("/api/v2/epg/window?hours=6", "none");
    assert_eq!(name.as_deref(), Some("The right show"));
    assert!(choose(&admin, r#"{"guide":"none"}"#).starts_with("HTTP/1.1 200"));
    assert_eq!(shown(&chosen).0.as_deref(), Some("nothing"));
    assert!(choose(&admin, r#"{"guide":"own"}"#).starts_with("HTTP/1.1 200"));
    assert_eq!(shown(&before), (None, before.clone()));

    let logged = "SELECT COUNT(*) FROM security_events WHERE kind = 'content_changed' AND path = '/api/admin/channel-guides'";
    let deadline = Instant::now() + Duration::from_secs(10);
    while conn.query_row(logged, [], |r| r.get::<_, i64>(0)).unwrap() < 3 {
        assert!(Instant::now() < deadline, "each change is in the log");
        std::thread::sleep(Duration::from_millis(50));
    }
}
