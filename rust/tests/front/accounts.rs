//! Sign-in, sign-up, pairing and passwords.

use super::*;

#[test]
fn the_route_gate_decides_with_the_live_account() {
    // A fresh secret for this run only.
    let mut bytes = [0u8; 24];
    getrandom::fill(&mut bytes).unwrap();
    let secret: String = bytes.iter().map(|b| format!("{b:02x}")).collect();
    let secret = secret.as_str();
    let front = start_with(&[("JWT_SECRET", secret)]);
    // The schema is set up before Node starts: the users table is there.
    let conn = rusqlite::Connection::open(front.data.join("database.db")).unwrap();
    conn.execute_batch(
        "INSERT INTO users (id, email, role, isActive, createdAt, updatedAt) VALUES
           (1, 'a@example.com', 'admin', 1, '', ''), (2, 'u@example.com', 'user', 1, '', ''), (3, 'd@example.com', 'user', 0, '', '');",
    )
    .unwrap();
    let exp = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .unwrap()
        .as_secs()
        + 3600;
    let bearer = |id: u32, role: &str| {
        format!(
            "Authorization: Bearer {}\r\n",
            token(
                secret,
                &format!(r#"{{"userId":{id},"role":"{role}","exp":{exp}}}"#)
            )
        )
    };
    let access = |request: String| {
        let echo = json_body(&exchange(front.port, &request, ""));
        (
            echo["headers"]["x-portalcast-access"]
                .as_str()
                .map(String::from),
            echo["headers"]["x-portalcast-role"]
                .as_str()
                .map(String::from),
        )
    };
    assert_eq!(
        access("GET /api/v2/movies HTTP/1.1\r\n".into())
            .0
            .as_deref(),
        Some("unauthorized")
    );
    assert_eq!(
        access("GET /api/auth/x HTTP/1.1\r\n".into()).0.as_deref(),
        Some("open")
    );
    assert_eq!(
        access(format!(
            "GET /api/v2/movies HTTP/1.1\r\n{}",
            bearer(1, "admin")
        )),
        (Some("allowed".into()), Some("admin".into()))
    );
    // A user's token claiming admin gets the account's role, and a change needs admin.
    assert_eq!(
        access(format!(
            "GET /api/v2/movies HTTP/1.1\r\n{}",
            bearer(2, "admin")
        )),
        (Some("allowed".into()), Some("user".into()))
    );
    assert_eq!(
        access(format!("POST /api/v2/x HTTP/1.1\r\n{}", bearer(2, "user")))
            .0
            .as_deref(),
        Some("forbidden")
    );
    assert_eq!(
        access(format!(
            "GET /api/v2/movies HTTP/1.1\r\n{}",
            bearer(3, "user")
        ))
        .0
        .as_deref(),
        Some("unauthorized")
    );
    // Node finds its route by the plain path: one written another way meets the same gate.
    for (method, path, who, decision) in [
        ("GET", "/%61pi/v2/movies", None, "unauthorized"),
        ("GET", "/%61%70%69/v2/movies?a=%61", None, "unauthorized"),
        ("POST", "/%61pi/v2/x", Some(2), "forbidden"),
        ("GET", "//../api/v2/movies", None, "unauthorized"),
        ("GET", "//x/%2e%2e/../api/v2/movies", None, "unauthorized"),
        ("GET", "/api/%70rofiles/x", Some(2), "forbidden"),
    ] {
        let signed_in = who.map(|id| bearer(id, "user")).unwrap_or_default();
        let said = access(format!("{method} {path} HTTP/1.1\r\n{signed_in}"));
        assert_eq!(said.0.as_deref(), Some(decision), "{method} {path}");
    }
    // A client cannot send its own decision; preflights are left to Node.
    assert_eq!(
        access("GET /api/v2/movies HTTP/1.1\r\nX-Portalcast-Access: allowed\r\nX-Portalcast-Role: admin\r\n".into()),
        (Some("unauthorized".into()), None)
    );
    assert_eq!(
        access("OPTIONS /api/v2/movies HTTP/1.1\r\n".into()),
        (None, None)
    );
}

#[test]
fn the_sign_in_routes_are_answered_here_with_nodes_stamp() {
    let mut bytes = [0u8; 24];
    getrandom::fill(&mut bytes).unwrap();
    let secret: String = bytes.iter().map(|b| format!("{b:02x}")).collect();
    let secret = secret.as_str();
    let front = start_with(&[("JWT_SECRET", secret)]);
    let conn = rusqlite::Connection::open(front.data.join("database.db")).unwrap();
    conn.execute_batch("INSERT INTO users (id, email, role, isActive, createdAt, updatedAt) VALUES (1, 'a@example.com', 'user', 1, '', '');").unwrap();
    let now = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .unwrap()
        .as_secs();
    let refresh = token(
        secret,
        &format!(
            r#"{{"userId":1,"type":"refresh","jti":"j1","fam":"famA","exp":{}}}"#,
            now + 86400
        ),
    );
    let hash = {
        use sha2::Digest;
        sha2::Sha256::digest(refresh.as_bytes())
            .iter()
            .map(|b| format!("{b:02x}"))
            .collect::<String>()
    };
    conn.execute(
        "INSERT INTO refresh_tokens (tokenHash, userId, family, expiresAt, createdAt, updatedAt) VALUES (?1, 1, 'famA', '2099-01-01 00:00:00.000 +00:00', '', '')",
        [&hash],
    )
    .unwrap();
    let post = |path: &str, extra: &str, body: &str| {
        exchange(
            front.port,
            &format!("POST {path} HTTP/1.1\r\nContent-Type: application/json\r\n{extra}"),
            body,
        )
    };
    // Before Node's stamp has arrived, Node answers.
    assert!(post("/api/auth/logout", "", "{}").contains("x-from: fake-node"));
    assert_eq!(
        json_body(&exchange(front.port, "GET /test/stamp HTTP/1.1\r\n", ""))["status"],
        204
    );

    // What the sign-in page asks: answered here, signed out or in; with a query, Node.
    for (path, starts) in [
        ("/api/auth/google/client-id", r#"{"clientId":"#),
        ("/api/auth/jellyfin/enabled", r#"{"enabled":false}"#),
        ("/api/auth/setup/status", r#"{"needsSetup":"#),
    ] {
        let answer = exchange(front.port, &format!("GET {path} HTTP/1.1\r\n"), "");
        assert!(
            answer.starts_with("HTTP/1.1 200") && !answer.contains("x-from: fake-node"),
            "{answer}"
        );
        assert!(
            answer.contains("x-catalog-version: boot.7.0.0.1"),
            "{answer}"
        );
        assert!(
            answer.split_once("\r\n\r\n").unwrap().1.starts_with(starts),
            "{answer}"
        );
        let odd = exchange(front.port, &format!("GET {path}?x=1 HTTP/1.1\r\n"), "");
        assert!(odd.contains("x-from: fake-node"), "{odd}");
    }

    let answer = post(
        "/api/auth/refresh",
        "Origin: https://app.example.org\r\n",
        &format!(r#"{{"refreshToken":"{refresh}"}}"#),
    );
    assert!(answer.starts_with("HTTP/1.1 200"), "{answer}");
    assert!(!answer.contains("x-from: fake-node"), "{answer}");
    for header in [
        "x-iptv: online",
        "x-catalog-version: boot.7.0.0.1",
        "x-home-version: boot.7.0.0.1.3",
        "access-control-allow-origin: https://app.example.org",
        "content-type: application/json; charset=utf-8",
    ] {
        assert!(answer.contains(header), "{header}: {answer}");
    }
    let tokens = json_body(&answer);
    let next = tokens["refreshToken"].as_str().unwrap().to_string();
    assert!(tokens["accessToken"].as_str().unwrap().split('.').count() == 3);
    let reason: Option<String> = conn
        .query_row(
            "SELECT revokedReason FROM refresh_tokens WHERE tokenHash = ?1",
            [&hash],
            |r| r.get(0),
        )
        .unwrap();
    assert_eq!(reason.as_deref(), Some("rotated"));
    // The answer was lost: the same token again gets the very same one. Once that was used it is a replay, half a
    // minute and more after its rotation: refused, and recorded.
    let ask = |refresh: &str| {
        let body = format!(r#"{{"refreshToken":"{refresh}"}}"#);
        post("/api/auth/refresh", "", &body)
    };
    conn.execute(
        "UPDATE refresh_tokens SET revokedAt = '2020-01-01 00:00:00.000 +00:00' WHERE tokenHash = ?1",
        [&hash],
    )
    .unwrap();
    assert_eq!(json_body(&ask(&refresh))["refreshToken"], next);
    let bearer = tokens["accessToken"].as_str().unwrap();
    let head = format!("GET /api/user/profile HTTP/1.1\r\nAuthorization: Bearer {bearer}\r\n");
    let profile = exchange(front.port, &head, "");
    assert!(profile.starts_with("HTTP/1.1 200"), "{profile}");
    let deadline = Instant::now() + Duration::from_secs(10);
    let used =
        "SELECT COUNT(*) FROM refresh_tokens WHERE revokedAt IS NULL AND lastUsedAt IS NOT NULL";
    while conn.query_row(used, [], |r| r.get::<_, i64>(0)).unwrap() == 0 {
        assert!(Instant::now() < deadline, "its use is noted");
        std::thread::sleep(Duration::from_millis(20));
    }
    assert!(ask(&refresh).starts_with("HTTP/1.1 401"));

    // A signed-in caller is answered here with their own Home version (the stamp's parts).
    let access = tokens["accessToken"].as_str().unwrap();
    let signed_in = post(
        "/api/auth/logout",
        &format!("Authorization: Bearer {access}\r\n"),
        "{}",
    );
    assert!(!signed_in.contains("x-from: fake-node"), "{signed_in}");
    assert!(
        signed_in.contains("x-home-version: boot.7.0.0.1.2.5.0.1.0.20426.1.c"),
        "{signed_in}"
    );
    // Left to Node: a body hapi reads otherwise.
    assert!(post("/api/auth/logout", "", "[1]").contains("x-from: fake-node"));
    assert!(post("/api/auth/logout", "", r#"{"__proto__":{}}"#).contains("x-from: fake-node"));
    assert!(
        exchange(
            front.port,
            "POST /api/auth/logout HTTP/1.1\r\nContent-Type: text/plain\r\n",
            "x"
        )
        .contains("x-from: fake-node")
    );

    let out = post(
        "/api/auth/logout",
        "",
        &format!(r#"{{"refreshToken":"{next}"}}"#),
    );
    assert_eq!(json_body(&out), serde_json::json!({ "success": true }));
    assert!(!out.contains("x-from: fake-node"));
    let open: i64 = conn
        .query_row(
            "SELECT COUNT(*) FROM refresh_tokens WHERE revokedAt IS NULL",
            [],
            |r| r.get(0),
        )
        .unwrap();
    assert_eq!(open, 0);
}

#[test]
fn password_sign_in_is_answered_here() {
    use hmac::{KeyInit, Mac};
    let mut bytes = [0u8; 24];
    getrandom::fill(&mut bytes).unwrap();
    let secret: String = bytes.iter().map(|b| format!("{b:02x}")).collect();
    let front = start_with(&[("JWT_SECRET", secret.as_str())]);
    // A stored hash as password.ts writes it ("iterations$hex"), at a low count for the test.
    let salt = "e2e-salt";
    let pbkdf2 = |password: &str, n: u32| {
        let prf = hmac::Hmac::<sha2::Sha512>::new_from_slice(password.as_bytes()).unwrap();
        let mut m = prf.clone();
        m.update(salt.as_bytes());
        m.update(&1u32.to_be_bytes());
        let mut u: Vec<u8> = m.finalize().into_bytes().to_vec();
        let mut out = u.clone();
        for _ in 1..n {
            let mut m = prf.clone();
            m.update(&u);
            u = m.finalize().into_bytes().to_vec();
            out.iter_mut().zip(&u).for_each(|(o, x)| *o ^= x);
        }
        out.iter().map(|b| format!("{b:02x}")).collect::<String>()
    };
    let conn = rusqlite::Connection::open(front.data.join("database.db")).unwrap();
    conn.execute(
        "INSERT INTO users (id, email, name, role, isActive, passwordHash, salt, createdAt, updatedAt) VALUES (1, 'a@example.com', 'A', 'user', 1, ?1, ?2, '', '')",
        [format!("1500${}", pbkdf2("e2e password", 1500)), salt.to_string()],
    )
    .unwrap();
    assert_eq!(
        json_body(&exchange(front.port, "GET /test/stamp HTTP/1.1\r\n", ""))["status"],
        204
    );
    let login = |body: &str| {
        exchange(
            front.port,
            "POST /api/auth/login HTTP/1.1\r\nContent-Type: application/json\r\n",
            body,
        )
    };

    let wrong = login(r#"{"email":"a@example.com","password":"nope"}"#);
    assert!(
        wrong.starts_with("HTTP/1.1 401") && !wrong.contains("x-from: fake-node"),
        "{wrong}"
    );
    let right = login(r#"{"email":" A@Example.com ","password":"e2e password","clientType":"tv"}"#);
    assert!(
        right.starts_with("HTTP/1.1 200") && !right.contains("x-from: fake-node"),
        "{right}"
    );
    assert!(right.contains("x-iptv: online"));
    let answer = json_body(&right);
    assert_eq!(
        answer["user"],
        serde_json::json!({ "id": 1, "email": "a@example.com", "name": "A", "role": "user", "avatarUrl": null })
    );
    let (client, last): (String, Option<String>) = conn
        .query_row("SELECT t.clientType, u.lastLogin FROM refresh_tokens t JOIN users u ON u.id = t.userId", [], |r| Ok((r.get(0)?, r.get(1)?)))
        .unwrap();
    assert_eq!(client, "tv");
    assert!(last.is_some());
    // The new session refreshes here too.
    let refreshed = exchange(
        front.port,
        "POST /api/auth/refresh HTTP/1.1\r\nContent-Type: application/json\r\n",
        &format!(
            r#"{{"refreshToken":"{}"}}"#,
            answer["refreshToken"].as_str().unwrap()
        ),
    );
    assert!(refreshed.starts_with("HTTP/1.1 200"), "{refreshed}");
    // An address with other letters is nobody's here, and answered here.
    let nobody = login(r#"{"email":"ä@example.com","password":"x"}"#);
    assert!(
        nobody.starts_with("HTTP/1.1 401") && !nobody.contains("x-from: fake-node"),
        "{nobody}"
    );
}

#[test]
fn the_tv_pairing_poll_is_answered_here() {
    let mut bytes = [0u8; 24];
    getrandom::fill(&mut bytes).unwrap();
    let secret: String = bytes.iter().map(|b| format!("{b:02x}")).collect();
    let front = start_with(&[("JWT_SECRET", secret.as_str())]);
    let conn = rusqlite::Connection::open(front.data.join("database.db")).unwrap();
    conn.execute(
        "INSERT INTO users (id, email, name, role, isActive, createdAt, updatedAt) VALUES (1, 'a@example.com', 'A', 'user', 1, '', '')",
        [],
    )
    .unwrap();
    let soon = portalcast_date(60_000);
    for (code, status, user) in [
        ("waiting", "pending", None),
        ("approved", "authorized", Some(1)),
    ] {
        conn.execute(
            "INSERT INTO device_codes (deviceCode, userCode, userId, status, expiresAt, createdAt, updatedAt) VALUES (?1, 'ABCDEF', ?2, ?3, ?4, '', '')",
            rusqlite::params![code, user, status, soon],
        )
        .unwrap();
    }
    assert_eq!(
        json_body(&exchange(front.port, "GET /test/stamp HTTP/1.1\r\n", ""))["status"],
        204
    );
    let poll = |code: &str| {
        exchange(
            front.port,
            "POST /api/auth/device/poll HTTP/1.1\r\nContent-Type: application/json\r\n",
            &format!(r#"{{"deviceCode":"{code}"}}"#),
        )
    };
    let waiting = poll("waiting");
    assert!(
        waiting.starts_with("HTTP/1.1 200") && !waiting.contains("x-from: fake-node"),
        "{waiting}"
    );
    assert_eq!(
        json_body(&waiting),
        serde_json::json!({ "status": "pending" })
    );
    let approved = poll("approved");
    assert!(!approved.contains("x-from: fake-node"), "{approved}");
    let answer = json_body(&approved);
    assert_eq!(answer["status"], "authorized");
    assert!(answer["accessToken"].is_string() && answer["refreshToken"].is_string());
    // The code is used up; the TV's session is a TV one.
    assert_eq!(
        json_body(&poll("approved")),
        serde_json::json!({ "status": "expired" })
    );
    let client: String = conn
        .query_row("SELECT clientType FROM refresh_tokens", [], |r| r.get(0))
        .unwrap();
    assert_eq!(client, "tv");
}

#[test]
fn without_a_public_address_node_makes_the_pairing_code() {
    let front = start_with(&[("JWT_SECRET", "e2e-only-no-public-url-0123456789abcdef")]);
    assert_eq!(
        json_body(&exchange(front.port, "GET /test/stamp HTTP/1.1\r\n", ""))["status"],
        204
    );
    let got = exchange(
        front.port,
        "POST /api/auth/device/code HTTP/1.1\r\nContent-Length: 0\r\n",
        "",
    );
    assert!(got.contains("x-from: fake-node"), "{got}");
}

#[test]
fn jellyfin_sign_in_is_answered_here() {
    use std::io::{Read, Write};
    // A stand-in Jellyfin: one sign-in, answered as Jellyfin answers it.
    let jellyfin = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
    let jellyfin_port = jellyfin.local_addr().unwrap().port();
    let asked = std::thread::spawn(move || {
        let (mut stream, _) = jellyfin.accept().unwrap();
        let mut seen = Vec::new();
        let mut buf = [0u8; 4096];
        loop {
            let n = stream.read(&mut buf).unwrap();
            seen.extend_from_slice(&buf[..n]);
            let text = String::from_utf8_lossy(&seen).to_string();
            if let Some(end) = text.find("\r\n\r\n") {
                let length: usize = text
                    .lines()
                    .find_map(|l| {
                        l.to_ascii_lowercase()
                            .strip_prefix("content-length:")
                            .map(|v| v.trim().parse().unwrap())
                    })
                    .unwrap_or(0);
                if seen.len() >= end + 4 + length {
                    break;
                }
            }
        }
        let body = r#"{"User":{"Id":"0123456789abcdef0123456789abcdef","Name":"Jelly","Policy":{"IsAdministrator":false,"IsDisabled":false}},"AccessToken":"jf-token"}"#;
        write!(stream, "HTTP/1.1 200 OK\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{body}", body.len()).unwrap();
        String::from_utf8(seen).unwrap()
    });

    let mut bytes = [0u8; 24];
    getrandom::fill(&mut bytes).unwrap();
    let secret: String = bytes.iter().map(|b| format!("{b:02x}")).collect();
    let front = start_with(&[("JWT_SECRET", secret.as_str())]);
    let conn = rusqlite::Connection::open(front.data.join("database.db")).unwrap();
    for (key, value) in [
        ("jellyfinSignIn", serde_json::json!(true)),
        (
            "jellyfinUrl",
            serde_json::json!(format!("http://127.0.0.1:{jellyfin_port}/")),
        ),
        ("jellyfinApiKey", serde_json::json!("an-api-key")),
        ("jellyfinNewUsers", serde_json::json!("allow")),
    ] {
        conn.execute(
            "INSERT INTO system_config (key, value, createdAt, updatedAt) VALUES (?1, ?2, '', '')",
            [
                format!("setting:{key}"),
                serde_json::json!({ "v": value }).to_string(),
            ],
        )
        .unwrap();
    }
    assert_eq!(
        json_body(&exchange(front.port, "GET /test/stamp HTTP/1.1\r\n", ""))["status"],
        204
    );
    assert_eq!(
        json_body(&exchange(
            front.port,
            "GET /test/settings-changed HTTP/1.1\r\n",
            ""
        ))["status"],
        204
    );
    let sign_in = || {
        exchange(
            front.port,
            "POST /api/auth/jellyfin HTTP/1.1\r\nContent-Type: application/json\r\n",
            r#"{"username":" jelly ","password":"pw","clientType":"tv"}"#,
        )
    };
    // The settings are read again in the background.
    let mut got = sign_in();
    for _ in 0..40 {
        if !got.contains("not turned on") {
            break;
        }
        std::thread::sleep(std::time::Duration::from_millis(50));
        got = sign_in();
    }
    assert!(
        got.starts_with("HTTP/1.1 200") && !got.contains("x-from: fake-node"),
        "{got}"
    );
    let answer = json_body(&got);
    assert_eq!(
        answer["user"]["email"],
        "0123456789abcdef0123456789abcdef@jellyfin.invalid"
    );
    assert_eq!(answer["user"]["name"], "Jelly");
    let sent = asked.join().unwrap();
    assert!(
        sent.starts_with("POST /Users/AuthenticateByName HTTP/1.1"),
        "{sent}"
    );
    assert!(
        sent.ends_with(r#"{"Username":"jelly","Pw":"pw"}"#),
        "{sent}"
    );
    let (client, stored): (String, String) = conn
        .query_row("SELECT t.clientType, u.jellyfinTokenEnc FROM refresh_tokens t JOIN users u ON u.id = t.userId", [], |r| Ok((r.get(0)?, r.get(1)?)))
        .unwrap();
    assert_eq!(client, "tv");
    // Stored encrypted, never as given.
    assert!(!stored.contains("jf-token"));
}

#[test]
fn accounts_are_made_and_passwords_set_here() {
    use serde_json::json;
    let (port, letters) = mail_relay();
    let (secret, admin_password) = (random_text(), random_text());
    let front = start_with(&[
        ("JWT_SECRET", secret.as_str()),
        ("ADMIN_PASSWORD", admin_password.as_str()),
        ("ADMIN_EMAIL", "boss@example.org; second@example.org"),
        ("SMTP_HOST", "127.0.0.1"),
        ("SMTP_PORT", port.as_str()),
        ("SMTP_USER", ""),
        ("SMTP_PASS", ""),
        ("SMTP_FROM", "TV <tv@example.org>"),
        ("PUBLIC_BASE_URL", ""),
    ]);
    stamped(&front);
    let ours = |answer: &str, code: u16| {
        assert!(
            answer.starts_with(&format!("HTTP/1.1 {code}"))
                && !answer.contains("x-from: fake-node"),
            "{answer}"
        );
    };

    // A sign-up: each admin hears of it. The same address again: the same answer, and no more letters.
    let person = json!({ "email": "New@example.org", "name": "N", "password": "Right-horse9" });
    let first = post_json(&front, "/api/auth/signup", "", person.clone());
    ours(&first, 200);
    let mut told: Vec<String> = (0..2)
        .map(|_| {
            let letter = next_letter(&letters);
            assert!(letter.contains("Email: new@example.org"), "{letter}");
            let to = letter.lines().find(|line| line.starts_with("RCPT"));
            to.unwrap().to_string()
        })
        .collect();
    told.sort();
    assert_eq!(
        told,
        ["RCPT TO:<boss@example.org>", "RCPT TO:<second@example.org>"]
    );
    let again = post_json(&front, "/api/auth/signup", "", person);
    ours(&again, 200);
    assert_eq!(json_body(&again), json_body(&first));

    // A new password by mail. The letter names no address of the request's.
    let conn = rusqlite::Connection::open(front.data.join("database.db")).unwrap();
    conn.busy_timeout(Duration::from_secs(5)).unwrap();
    let changed = conn.execute("UPDATE users SET isActive = 1", []).unwrap();
    assert_eq!(changed, 1);
    let elsewhere = "X-Forwarded-Host: elsewhere.example\r\nX-Forwarded-Proto: https\r\n";
    let email = json!({ "email": "new@example.org" });
    let asked = post_json(&front, "/api/auth/forgot-password", elsewhere, email);
    ours(&asked, 200);
    let letter = next_letter(&letters);
    assert!(letter.contains("RCPT TO:<new@example.org>"), "{letter}");
    assert!(
        !letter.contains("elsewhere") && !letter.contains("://"),
        "{letter}"
    );
    let token = letter
        .split_once("/#/reset-password?token=")
        .map(|(_, rest)| &rest[..64])
        .unwrap();
    let reset = json!({ "token": token, "password": "Other-horse8" });
    let done = post_json(&front, "/api/auth/reset-password", "", reset.clone());
    ours(&done, 200);
    let used = post_json(&front, "/api/auth/reset-password", "", reset);
    ours(&used, 400);
    let login = |password: &str| {
        let body = json!({ "email": "new@example.org", "password": password });
        post_json(&front, "/api/auth/login", "", body)
    };
    ours(&login("Right-horse9"), 401);
    ours(&login("Other-horse8"), 200);

    // The admin password; a wrong one is recorded.
    let admin = |password: &str| {
        let body = json!({ "password": password });
        post_json(&front, "/api/auth/admin", "", body)
    };
    ours(&admin("wrong"), 401);
    let right = admin(&admin_password);
    ours(&right, 200);
    assert_eq!(json_body(&right)["success"], true);
    let deadline = Instant::now() + Duration::from_secs(20);
    loop {
        let recorded: i64 = conn
            .query_row(
                "SELECT COUNT(*) FROM security_events WHERE kind = 'login_failed' AND path = '/api/auth/admin' AND detail = 'admin password'",
                [],
                |r| r.get(0),
            )
            .unwrap();
        if recorded == 1 {
            break;
        }
        assert!(Instant::now() < deadline, "{recorded} events");
        std::thread::sleep(Duration::from_millis(100));
    }

    // Two sign-ups so far; past the fifth they are too many.
    for _ in 0..3 {
        ours(&post_json(&front, "/api/auth/signup", "", json!({})), 400);
    }
    let sixth = json_body(&post_json(&front, "/api/auth/signup", "", json!({})));
    assert_eq!(sixth["headers"]["x-portalcast-gate"], "throttled");
}

#[test]
fn the_first_set_up_is_answered_here() {
    use serde_json::json;
    let secret = random_text();
    let front = start_with(&[
        ("JWT_SECRET", secret.as_str()),
        ("ADMIN_PASSWORD", ""),
        ("ADMIN_EMAIL", ""),
    ]);
    stamped(&front);
    let body = json!({ "email": "boss@example.org", "name": "Boss", "password": "ten letters" });
    let done = post_json(&front, "/api/auth/setup", "", body.clone());
    assert!(
        done.starts_with("HTTP/1.1 200") && !done.contains("x-from: fake-node"),
        "{done}"
    );
    assert_eq!(json_body(&done)["user"]["role"], "admin");
    let again = post_json(&front, "/api/auth/setup", "", body);
    assert!(again.starts_with("HTTP/1.1 409"), "{again}");
    let status = exchange(front.port, "GET /api/auth/setup/status HTTP/1.1\r\n", "");
    assert_eq!(json_body(&status)["needsSetup"], false);
    // Node hears that the admin email was saved.
    let deadline = Instant::now() + Duration::from_secs(20);
    loop {
        let heard = exchange(front.port, "GET /test/setting-saved HTTP/1.1\r\n", "");
        if json_body(&heard) == json!({ "key": "adminEmail" }) {
            break;
        }
        assert!(Instant::now() < deadline, "{heard}");
        std::thread::sleep(Duration::from_millis(50));
    }
}

#[test]
fn accounts_can_be_left_to_node_and_its_mails_go_out_here() {
    let (port, letters) = mail_relay();
    let secret = random_text();
    let front = start_with(&[
        ("JWT_SECRET", secret.as_str()),
        ("RUST_LEAVE", "accounts"),
        ("ADMIN_EMAIL", "boss@example.org"),
        ("SMTP_HOST", "127.0.0.1"),
        ("SMTP_PORT", port.as_str()),
        ("SMTP_USER", ""),
        ("SMTP_PASS", ""),
        ("SMTP_FROM", "tv@example.org"),
    ]);
    stamped(&front);
    for route in [
        "signup",
        "forgot-password",
        "reset-password",
        "setup",
        "admin",
    ] {
        let path = format!("/api/auth/{route}");
        let answer = post_json(&front, &path, "", serde_json::json!({}));
        assert!(answer.contains("x-from: fake-node"), "{answer}");
    }
    let ask = |letter: &str| {
        let head = format!("GET /test/mail?letter={letter} HTTP/1.1\r\n");
        json_body(&exchange(front.port, &head, ""))
    };
    let sent = ask("%7B%22kind%22:%22test%22,%22to%22:%22a@example.org%22%7D");
    assert_eq!(
        sent,
        serde_json::json!({ "status": 200, "said": { "ok": true } })
    );
    assert!(next_letter(&letters).contains("RCPT TO:<a@example.org>"));
    let person = "%22name%22:%22A%22,%22email%22:%22a@example.org%22%7D";
    for (kind, to) in [
        ("approved", "a@example.org"),
        ("approval", "boss@example.org"),
    ] {
        let sent = ask(&format!("%7B%22kind%22:%22{kind}%22,{person}"));
        assert_eq!(sent["said"]["ok"], true, "{sent}");
        let letter = next_letter(&letters);
        assert!(letter.contains(&format!("RCPT TO:<{to}>")), "{letter}");
    }
    assert_eq!(ask("%7B%7D")["status"], 400);
}

/// Whoever hangs up while a password is hashed misses the answer; everything else is done.
#[test]
fn hanging_up_loses_no_follow_up() {
    use serde_json::json;
    let secret = random_text();
    let front = start_with(&[
        ("JWT_SECRET", secret.as_str()),
        ("ADMIN_PASSWORD", ""),
        ("ADMIN_EMAIL", ""),
        ("ADMIN_LOGIN_RATE_LIMIT_MAX", "1000"),
    ]);
    stamped(&front);
    let hang_up = |path: &str, body: serde_json::Value| {
        let body = body.to_string();
        let mut stream = connect(front.port);
        let length = body.len();
        let head = format!(
            "POST {path} HTTP/1.1\r\nHost: localhost\r\nContent-Type: application/json\r\nContent-Length: {length}\r\n\r\n"
        );
        stream.write_all((head + &body).as_bytes()).unwrap();
        // Long enough to be read, not to be answered.
        std::thread::sleep(Duration::from_millis(100));
    };
    let conn = rusqlite::Connection::open(front.data.join("database.db")).unwrap();
    conn.busy_timeout(Duration::from_secs(5)).unwrap();
    let deadline = Instant::now() + Duration::from_secs(40);
    let wrong = json!({ "email": "nobody@example.org", "password": "x" });
    hang_up("/api/auth/login", wrong);
    loop {
        let sql = "SELECT COUNT(*) FROM security_events WHERE kind = 'login_failed'";
        let recorded: i64 = conn.query_row(sql, [], |r| r.get(0)).unwrap();
        if recorded > 0 {
            break;
        }
        assert!(Instant::now() < deadline, "the wrong password is recorded");
        std::thread::sleep(Duration::from_millis(100));
    }
    let boss = json!({ "email": "boss@example.org", "password": "ten letters" });
    hang_up("/api/auth/setup", boss);
    loop {
        let heard = exchange(front.port, "GET /test/setting-saved HTTP/1.1\r\n", "");
        if json_body(&heard) == json!({ "key": "adminEmail" }) {
            break;
        }
        assert!(Instant::now() < deadline, "Node hears of the setting");
        std::thread::sleep(Duration::from_millis(100));
    }
}

/// Many sign-ins at once: some are sent away, and everything that hashes nothing goes on meanwhile.
#[test]
fn a_flood_of_sign_ins_leaves_the_server_answering() {
    let secret = random_text();
    let front = start_with(&[
        ("JWT_SECRET", secret.as_str()),
        ("ADMIN_LOGIN_RATE_LIMIT_MAX", "1000"),
        ("SECURITY_BAN_AFTER", "1000"),
    ]);
    stamped(&front);
    std::thread::scope(|scope| {
        let tries: Vec<_> = (0..40)
            .map(|i| {
                let front = &front;
                scope.spawn(move || {
                    let email = format!("nobody{i}@example.org");
                    let body = serde_json::json!({ "email": email, "password": "x" });
                    post_json(front, "/api/auth/login", "", body)
                })
            })
            .collect();
        for _ in 0..5 {
            std::thread::sleep(Duration::from_millis(100));
            let began = Instant::now();
            let status = "GET /api/auth/setup/status HTTP/1.1\r\n";
            let answer = exchange(front.port, status, "");
            assert!(answer.starts_with("HTTP/1.1 200"), "{answer}");
            assert!(began.elapsed() < Duration::from_secs(3));
        }
        for answer in tries.into_iter().map(|t| t.join().unwrap()) {
            let refused = answer.starts_with("HTTP/1.1 401");
            let busy = answer.starts_with("HTTP/1.1 503") && answer.contains("retry-after: 5");
            assert!(refused || busy, "{answer}");
        }
    });
}

/// Requests that would make Node hash a password: none with a query, and one that comes too slowly takes
/// nobody's turn.
#[test]
fn what_node_hashes_is_held_back_too() {
    let secret = random_text();
    let front = start_with(&[("JWT_SECRET", secret.as_str())]);
    stamped(&front);
    let body = || serde_json::json!({ "email": "a@example.org", "password": "x" });
    for path in ["login?x", "signup?x=1", "setup?", "reset-password?x"] {
        let answer = post_json(&front, &format!("/api/auth/{path}"), "", body());
        assert!(answer.starts_with("HTTP/1.1 400"), "{path}: {answer}");
        assert!(!answer.contains("x-from: fake-node"), "{path}: {answer}");
    }
    let head = "POST /api/auth/login HTTP/1.1\r\nHost: localhost\r\nContent-Type: application/json\r\nTransfer-Encoding: chunked\r\n";
    let mut slow: Vec<_> = (0..3).map(|_| connect(front.port)).collect();
    for stream in &mut slow {
        write!(stream, "{head}\r\n5\r\n{{\"ema").unwrap();
    }
    std::thread::sleep(Duration::from_millis(200));
    // Chunked, whole: Node reads it, as before.
    let mut stream = connect(front.port);
    let text = body().to_string();
    let length = text.len();
    write!(
        stream,
        "{head}Connection: close\r\n\r\n{length:x}\r\n{text}\r\n0\r\n\r\n"
    )
    .unwrap();
    let mut answer = String::new();
    stream.read_to_string(&mut answer).unwrap();
    assert!(answer.contains("x-from: fake-node"), "{answer}");
    assert_eq!(json_body(&answer)["body"], text.as_str());
}
