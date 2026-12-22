//! Replays rust/tests/cases/provider-xmltv.json: what Node's own code keeps of each guide.

use super::*;
use serde_json::{Map, Value, json};

fn recorded() -> Vec<Value> {
    let file = std::path::Path::new(env!("CARGO_MANIFEST_DIR"))
        .join("rust/tests/cases/provider-xmltv.json");
    let all: Value = serde_json::from_str(&std::fs::read_to_string(file).unwrap()).unwrap();
    all.as_array().unwrap().clone()
}

/// Read in pieces of `size` bytes.
fn made(text: &[u8], size: usize, now: i64) -> Guide {
    let mut reader = Reader::new(now);
    for piece in text.chunks(size) {
        reader.push(piece);
    }
    reader.finish(5).unwrap()
}

/// As the recording writes it: `{programmes: {channel: [[start, stop, title]]}, names: {name: channel}}`.
fn shown(guide: &Guide) -> Value {
    let mut programmes = Map::new();
    for id in guide.channels.keys() {
        let of = guide.of(id).unwrap().iter();
        let of = of.map(|p| json!([p.start, p.stop, guide.title(p)]));
        programmes.insert(id.to_string(), of.collect());
    }
    let names = guide.names.iter();
    let names = names.map(|(name, id)| (name.to_string(), Value::from(&**id)));
    json!({ "programmes": programmes, "names": names.collect::<Map<_, _>>() })
}

#[test]
fn a_guide_is_read_as_node_reads_it() {
    let cases = recorded();
    assert!(cases.len() > 60, "{}", cases.len());
    let mut differ = Vec::new();
    for case in &cases {
        let name = case["name"].as_str().unwrap();
        let text = case["text"].as_str().unwrap();
        let now = case["now"].as_i64().unwrap();
        // Where it does better on purpose, `rust` says what it makes of it.
        let want = case.get("rust").unwrap_or(&case["guide"]);
        for size in [1, 7, 4096] {
            let got = shown(&made(text.as_bytes(), size, now));
            if got != *want {
                differ.push(format!("{name}, by {size}:\n   got {got}\n  want {want}"));
                break;
            }
        }
    }
    let count = differ.len();
    differ.truncate(20);
    assert!(differ.is_empty(), "{count} differ:\n{}", differ.join("\n"));
}

const NOW: i64 = 1_800_000_000;

fn programme(start: &str, title: &str) -> String {
    format!("<programme channel=\"a\" start=\"{start}\"><title>{title}</title></programme>")
}

/// Something that begins and never ends takes nothing with it, and is not held for ever.
#[test]
fn junk_is_let_go() {
    let mut reader = Reader::new(NOW);
    reader.push(b"<programme channel=\"a\" start=\"20270115080000\">");
    for _ in 0..40 {
        reader.push(&[b'x'; 64 * 1024]);
    }
    assert!(reader.rest.len() <= LONGEST, "{}", reader.rest.len());
    reader.push(programme("20270115080000", "After it").as_bytes());
    let guide = reader.finish(1).unwrap();
    let titles: Vec<_> = guide.of("a").unwrap().iter().collect();
    assert_eq!(titles.len(), 1);
    assert_eq!(guide.title(titles[0]), "After it");
}

/// A title that comes again is held once.
#[test]
fn titles_are_held_once() {
    let mut text = String::new();
    for hour in 0..24 {
        text += &programme(&format!("20270115{hour:02}0000"), "The same long title");
    }
    let guide = made(text.as_bytes(), 1000, NOW);
    assert_eq!(guide.of("a").unwrap().len(), 24);
    assert_eq!(guide.text, "The same long title");
    assert!(guide.held() > 24 * size_of::<Programme>());
    assert_eq!(guide.channels(), 1);
    assert!(guide.of("b").is_none());
}

/// Bytes that are no UTF-8 become U+FFFD, as in Node.
#[test]
fn a_guide_in_another_coding_is_read() {
    let mut text = programme("20270115080000", "Caf#").into_bytes();
    let at = text.iter().position(|b| *b == b'#').unwrap();
    text[at] = 0xe9;
    let guide = made(&text, 3, NOW);
    assert_eq!(guide.title(&guide.of("a").unwrap()[0]), "Caf\u{fffd}");
}
