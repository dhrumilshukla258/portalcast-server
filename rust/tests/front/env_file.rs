//! What is only in the `.env` file, without Node (rust/crates/base/src/env_file.rs).

use super::*;

/// `.env` in the folder the server is started in names the database and the secret, and nothing else does.
#[test]
fn a_server_without_node_goes_by_its_env_file() {
    let port = free_port();
    let data = std::env::temp_dir().join(format!("pc-env-file-{port}"));
    let (work, kept) = (data.join("work"), data.join("kept"));
    std::fs::create_dir_all(&work).unwrap();
    let text = format!(
        "SQLITE_DB_PATH='{}'\nJWT_SECRET=\"only-in-the-file-0123456789-0123456789\"\nPORT=1\n",
        kept.join("mine.db").display()
    );
    std::fs::write(work.join(".env"), text).unwrap();
    let child = Command::new(env!("CARGO_BIN_EXE_portalcast"))
        .current_dir(&work)
        .env("PORTALCAST_ALONE", "1")
        .env("PORTALCAST_NODE", "there-is-no-node")
        .env("TZ", "UTC")
        // The environment wins over the file.
        .env("PORT", port.to_string())
        .env_remove("SQLITE_DB_PATH")
        .env_remove("JWT_SECRET")
        .env_remove("DOTENV_CONFIG_PATH")
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .spawn()
        .unwrap();
    let front = Front { child, port, data };
    let deadline = Instant::now() + Duration::from_secs(60);
    while !is_up(port) {
        assert!(Instant::now() < deadline, "it did not start");
        std::thread::sleep(Duration::from_millis(50));
    }
    let answer = exchange(front.port, "GET /api/health HTTP/1.1\r\n", "");
    assert!(answer.starts_with("HTTP/1.1 200"), "{answer}");
    assert!(kept.join("mine.db").is_file());
    assert!(!work.join("database.db").exists());
    // The file's secret counts: none was made.
    assert!(!kept.join("secret.key").exists() && !work.join("secret.key").exists());
}
