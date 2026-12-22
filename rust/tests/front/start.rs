//! The whole program at once, with everything on.

use super::*;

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
