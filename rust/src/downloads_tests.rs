use super::*;
use serde_json::json;

fn recorded() -> Value {
    let file = portalcast_base::testing::cases().join("leftovers.json");
    serde_json::from_str(&std::fs::read_to_string(file).expect("leftovers.json")).expect("json")
}

#[test]
fn the_route_is_get_and_head_of_one_path() {
    assert!(is_asked(&Method::GET, "/api/v2/download"));
    assert!(is_asked(&Method::HEAD, "/api/v2/download"));
    assert!(!is_asked(&Method::POST, "/api/v2/download"));
    assert!(!is_asked(&Method::GET, "/api/v2/download/"));
    assert!(!is_asked(&Method::GET, "/api/v2/download-link"));
}

#[test]
fn names_are_cleaned_and_sent_twice() {
    let name = disposition(Some("Amber Tide (2019)"), false, Some("7"), "mp4");
    assert_eq!(
        name,
        "attachment; filename=\"Amber Tide (2019).mp4\"; filename*=UTF-8''Amber%20Tide%20%282019%29.mp4"
    );
    let name = disposition(Some("a/b\\c\"d"), false, Some("7"), "mp4");
    assert!(
        name.starts_with("attachment; filename=\"abcd.mp4\""),
        "{name}"
    );
    let name = disposition(Some("  \u{a0} "), true, Some("9"), "ts");
    assert!(
        name.starts_with("attachment; filename=\"episode_9.ts\""),
        "{name}"
    );
    let name = disposition(None, false, Some("7"), "mp4");
    assert!(
        name.starts_with("attachment; filename=\"movie_7.mp4\""),
        "{name}"
    );
    let name = disposition(Some("Zwölf 100%"), false, Some("7"), "mp4");
    assert!(name.contains("filename=\"Zw_lf 100_.mp4\""), "{name}");
    assert!(
        name.ends_with("filename*=UTF-8''Zw%C3%B6lf%20100%25.mp4"),
        "{name}"
    );
    assert!(HeaderValue::from_str(&name).is_ok());
}

#[test]
fn a_token_is_read_as_javascript_reads_it() {
    let target = Target::of(&json!({"id": "7", "series": 0, "isSeries": 1, "cmd": "x"})).unwrap();
    assert_eq!(target.id.as_deref(), Some("7"));
    assert_eq!(target.series, None);
    assert!(target.is_series);
    assert!(Target::of(&json!({"id": 7})).is_err());
    assert!(Target::of(&json!({"cmd": ["a"]})).is_err());
    let target = Target::of(&json!({"id": "7", "cmd": ""})).unwrap();
    assert_eq!(target.cmd, None);
    // What a portal is asked: its own command, never an address a CDN gave.
    let own = Target::of(&json!({"id": "7", "cmd": "ffmpeg http://x/y"})).unwrap();
    assert_eq!(own.internal_cmd(), None);
    let own = Target::of(&json!({"id": "7", "cmd": "/media/file_7.mpg"})).unwrap();
    assert_eq!(own.asked(None)["cmd"], "/media/file_7.mpg");
    assert_eq!(own.asked(None)["series"], "0");
}

#[test]
fn the_names_node_made_are_made_the_same() {
    let all = recorded();
    let mut seen = 0;
    for case in all["downloads"]["cases"].as_array().unwrap() {
        let said = case["answer"]["headers"]["content-disposition"].as_str();
        let (Some(said), None) = (said, case.get("rust")) else {
            continue;
        };
        let payload = &case["payload"];
        let cmd = payload["cmd"].as_str().unwrap_or_default();
        let ending = if cmd.contains(".m3u8") {
            "ts".to_string()
        } else {
            ending_of(cmd).to_str().unwrap().to_string()
        };
        let title = payload["title"].as_str();
        let is_series = payload["isSeries"].as_bool().unwrap_or(false);
        let id = payload["id"].as_str();
        let ours = disposition(title, is_series, id, &ending);
        let plain = ours.split("; filename*=").next().unwrap();
        assert_eq!(plain, said.replace('%', "_"), "{}", case["name"]);
        seen += 1;
    }
    assert!(seen > 40, "{seen}");
}

#[test]
fn only_plain_ranges_are_asked_of_the_provider() {
    for yes in ["bytes=0-", "bytes=100-199", "bytes=5-5"] {
        assert!(is_plain_range(yes), "{yes}");
    }
    for no in [
        "bytes=-10",
        "bytes=9-3",
        "bytes=1-2,5-6",
        "BYTES=5-6",
        "items=0-9",
        "bytes=",
        "bytes=a-",
        "bytes=1-b",
        "bytes=1234567890123456-",
    ] {
        assert!(!is_plain_range(no), "{no}");
    }
}

#[test]
fn an_answer_that_does_not_start_where_asked_is_asked_for_again() {
    let place = |value: &str| {
        let mut headers = HeaderMap::new();
        headers.insert(header::CONTENT_RANGE, HeaderValue::from_str(value).unwrap());
        headers
    };
    let range = "bytes=1000-";
    let part = StatusCode::PARTIAL_CONTENT;
    assert!(!must_start_over(
        part,
        &place("bytes 1000-4999/5000"),
        range
    ));
    assert!(must_start_over(part, &place("bytes 0-4999/5000"), range));
    assert!(must_start_over(part, &HeaderMap::new(), range));
    assert!(must_start_over(
        StatusCode::RANGE_NOT_SATISFIABLE,
        &HeaderMap::new(),
        range
    ));
    // A provider that ignores the range sends the whole file: hapi's rules cut it.
    assert!(!must_start_over(StatusCode::OK, &HeaderMap::new(), range));
    assert!(!must_start_over(
        StatusCode::FORBIDDEN,
        &HeaderMap::new(),
        range
    ));
}

#[test]
fn a_stalled_app_is_let_go_after_the_relays_limit() {
    assert_eq!(STALLED, VIDEO.silent);
    assert!(player(Some("bytes=5-")).contains_key(header::RANGE));
    assert!(!player(None).contains_key(header::RANGE));
}
