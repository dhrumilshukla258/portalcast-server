//! Replays rust/tests/cases/provider-m3u.json: the library Node's own code makes of each playlist, to the
//! byte of its file, and its ids.

use super::*;
use serde_json::Value;

fn recorded() -> Value {
    let file =
        std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("rust/tests/cases/provider-m3u.json");
    serde_json::from_str(&std::fs::read_to_string(file).unwrap()).unwrap()
}

fn written(library: &Library) -> String {
    let mut out = Vec::new();
    library.write(&mut out).unwrap();
    String::from_utf8(out).unwrap()
}

/// Read in pieces of `size` bytes.
fn made(text: &str, size: usize, now: u64) -> Result<Library, &'static str> {
    let mut reader = Reader::default();
    for piece in text.as_bytes().chunks(size) {
        reader.push(piece);
    }
    reader.finish(now)
}

/// Where two texts part, with what stands around it.
fn first_difference(got: &str, node: &str) -> String {
    let same = got.bytes().zip(node.bytes()).take_while(|(a, b)| a == b);
    let at = same.count();
    let around = |text: &str| -> String {
        let from = text.floor_char_boundary(at.saturating_sub(80));
        text[from..].chars().take(160).collect()
    };
    format!("at {at}:\n   got {}\n  node {}", around(got), around(node))
}

#[test]
fn a_playlist_becomes_nodes_library() {
    let all = recorded();
    let cases = all["libraries"].as_array().unwrap();
    assert!(cases.len() > 100, "{}", cases.len());
    let half = Regex::new(r"\\ud[89ab][0-9a-f]{2}").unwrap();
    let mut differ = Vec::new();
    for case in cases {
        let name = case["name"].as_str().unwrap();
        let text = case["text"].as_str().unwrap();
        let now = case["now"].as_u64().unwrap();
        let Some(node) = case["library"].as_str() else {
            assert!(made(text, 7, now).is_err(), "{name}: no entries");
            continue;
        };
        // Half a surrogate pair is written as an escape there.
        let node = half.replace_all(node, "\u{fffd}");
        for size in [1, 7, 4096] {
            let got = made(text, size, now).map(|library| written(&library));
            let got = got.unwrap_or_else(|why| panic!("{name}: {why}"));
            if got != node {
                differ.push(format!("{name}: {}", first_difference(&got, &node)));
                break;
            }
        }
        // And from the file, whoever wrote it.
        let read = Library::read(&node).unwrap_or_else(|| panic!("{name}: not read"));
        assert!(written(&read) == node, "{name}: read and written again");
    }
    let count = differ.len();
    differ.truncate(20);
    assert!(differ.is_empty(), "{count} differ:\n{}", differ.join("\n"));
}

/// With characters outside the basic plane, and without any.
#[test]
fn ids_are_nodes() {
    let all = recorded();
    let ids = all["ids"].as_array().unwrap();
    assert!(ids.len() > 10);
    for id in ids {
        let text = id[0].as_str().unwrap();
        assert_eq!(Hash::of(text).id(), id[1].as_u64().unwrap(), "{text}");
    }
}

const LIST: &str = "#EXTM3U\n\
    #EXTINF:-1 group-title=\"Films\",A\nhttp://h.invalid/a.mkv\n\
    #EXTINF:-1 group-title=\"Films\",A\nhttp://h.invalid/b.mkv\n\
    #EXTINF:-1 group-title=\"Shows\",B S01E02\nhttp://h.invalid/c.mkv\n\
    #EXTINF:-1,One\nhttp://h.invalid/live/1\n";

#[test]
fn titles_are_found_by_their_ids() {
    let library = made(LIST, 4096, 5).unwrap();
    let ids: Vec<String> = library.movies.iter().map(|m| m.id.to_string()).collect();
    assert_ne!(ids[0], ids[1], "the same name twice");
    for (id, url) in ids
        .iter()
        .zip(["http://h.invalid/a.mkv", "http://h.invalid/b.mkv"])
    {
        assert_eq!(library.text(library.movie(id).unwrap().url), url);
        assert!(library.channel(id).is_none());
        assert!(library.movie(&format!("0{id}")).is_none());
        assert!(library.movie(&format!("+{id}")).is_none());
    }
    assert!(library.movie("").is_none());
    assert!(library.movie("x").is_none());
    let show = &library.shows[0];
    assert!(library.show(&show.id.to_string()).is_some());
    let episodes = library.episodes_of(show);
    assert_eq!((episodes[0].season, episodes[0].number), (1, 2));
    let found = library.episode(&episodes[0].id.to_string()).unwrap();
    assert_eq!(library.text(found.name), "B S01E02");
    assert_eq!(library.text(library.channels[0].name), "One");
}

/// A file that was cut, or is another one, is none: the playlist is then downloaded again.
#[test]
fn a_file_is_whole_or_none() {
    let whole = written(&made(LIST, 4096, 5).unwrap());
    assert!(Library::read(&whole).is_some());
    for end in 0..whole.len() {
        assert!(Library::read(&whole[..end]).is_none(), "{end}");
    }
    for other in ["{}", "[]", "null", r#"{"builtAt":[]}"#, "\"x]}"] {
        assert!(Library::read(other).is_none(), "{other}");
    }
    let odd = whole.replacen("\"groupId\":\"", "\"groupId\":\"9", 1);
    assert!(Library::read(&odd).is_none(), "a group that is not there");
}

/// Bytes that are no UTF-8 become U+FFFD, as in Node; a line may be cut anywhere.
#[test]
fn a_list_in_another_coding_is_read() {
    let mut reader = Reader::default();
    for byte in b"#EXTINF:-1,Caf\xe9\r\nhttp://h.invalid/1\r\n" {
        reader.push(&[*byte]);
    }
    let library = reader.finish(1).unwrap();
    assert_eq!(library.text(library.channels[0].name), "Caf\u{fffd}");
    assert!(library.held() > 0);
}

#[test]
fn a_name_is_cut_as_javascript_cuts_it() {
    let cut = |text: &str, units: usize| {
        let cut = Cut::at(text, units);
        (cut.text.clone(), cut.whole().to_string(), cut.half)
    };
    assert_eq!(cut("abc", 3), ("abc".into(), "abc".into(), None));
    assert_eq!(cut("abc", 2), ("ab".into(), "ab".into(), None));
    assert_eq!(cut("a\u{1f600}b", 3).0, "a\u{1f600}");
    let half = cut("a\u{1f600}b", 2);
    assert_eq!(half, ("a\u{fffd}".into(), "a".into(), Some(0xd83d)));
}
