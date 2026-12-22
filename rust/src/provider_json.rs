//! A provider's answers as Node's client gives them on: JSON in the form `JSON.stringify(JSON.parse(text))`
//! writes it (catalog_build_json.rs), and a text that is no JSON as one JSON string (axios keeps it as
//! it came). Values are read from that text by their place in it; nothing is made a tree of, so a list
//! of 50,000 channels is held once.

#![allow(dead_code)] // wired by the lead

use crate::catalog_build_json::{Stored, each_item};
use std::ops::Range;
use std::sync::Arc;

/// An answer's bytes as Node reads them: UTF-8 (what is not becomes U+FFFD), a mark before it left out.
/// Err: JSON whose JavaScript form is not certain (nested deeper than 200). The bytes are used up: a
/// list of channels is some 20 MB, and is held twice at most.
pub fn read_body(bytes: Vec<u8>) -> Result<Arc<str>, String> {
    let mut bytes = match String::from_utf8(bytes) {
        Ok(text) => text.into_bytes(),
        Err(odd) => String::from_utf8_lossy(odd.as_bytes())
            .into_owned()
            .into_bytes(),
    };
    let mark = "\u{feff}".as_bytes();
    let skipped = if bytes.starts_with(mark) {
        mark.len()
    } else {
        0
    };
    // As the one entry of the one entry of a list: an object that is an entry itself is given with its
    // keys as they were written.
    drop(bytes.splice(..skipped, *b"[["));
    bytes.extend_from_slice(b"]]");
    let mut json: Option<Arc<str>> = None;
    let mut count = 0;
    let is_list = each_item(Stored::Text(&bytes), &mut |item| {
        count += 1;
        json = inside(item.whole());
        Ok(())
    })?;
    if is_list
        && count == 1
        && let Some(json) = json
    {
        return Ok(json);
    }
    let text = &bytes[2..bytes.len() - 2];
    Ok(quoted(&String::from_utf8_lossy(text)).into())
}

/// The one value between the brackets. `1,2` is a list there, and no JSON.
fn inside(list: &[u8]) -> Option<Arc<str>> {
    let value = list.strip_prefix(b"[")?.strip_suffix(b"]")?;
    if value.is_empty() || end_of(value, 0) != value.len() {
        return None;
    }
    std::str::from_utf8(value).ok().map(Arc::from)
}

/// `JSON.stringify(text)`.
pub fn quoted(text: &str) -> String {
    serde_json::Value::from(text).to_string()
}

/// Where the value that starts at `at` ends, in text as `JSON.stringify` writes it.
fn end_of(text: &[u8], mut at: usize) -> usize {
    let mut depth = 0usize;
    while let Some(b) = text.get(at) {
        match b {
            b'"' => {
                at = end_of_string(text, at);
                continue;
            }
            b'[' | b'{' => depth += 1,
            b',' if depth == 0 => return at,
            b']' | b'}' if depth == 0 => return at,
            b']' | b'}' => depth -= 1,
            _ => {}
        }
        at += 1;
    }
    text.len()
}

/// Just past the closing quote of the string that starts at `at`.
fn end_of_string(text: &[u8], at: usize) -> usize {
    let mut at = at + 1;
    while let Some(b) = text.get(at) {
        match b {
            b'\\' => at += 2,
            b'"' => return at + 1,
            _ => at += 1,
        }
    }
    text.len()
}

/// An object's members: the places of each key (with its quotes) and value in the whole text.
pub struct Members<'a> {
    text: &'a str,
    at: usize,
}

impl Iterator for Members<'_> {
    type Item = (Range<usize>, Range<usize>);

    fn next(&mut self) -> Option<Self::Item> {
        let text = self.text.as_bytes();
        if text.get(self.at) != Some(&b'"') {
            return None;
        }
        let key = self.at..end_of_string(text, self.at);
        let start = key.end + 1;
        let end = end_of(text, start);
        self.at = end + usize::from(text.get(end) == Some(&b','));
        Some((key, start..end))
    }
}

/// The members of the object that starts at `at`; None when none does.
pub fn members(text: &str, at: usize) -> Option<Members<'_>> {
    let is_object = text.as_bytes().get(at) == Some(&b'{');
    is_object.then_some(Members { text, at: at + 1 })
}

/// A list's entries: their places in the whole text.
pub struct Entries<'a> {
    text: &'a str,
    at: usize,
}

impl Iterator for Entries<'_> {
    type Item = Range<usize>;

    fn next(&mut self) -> Option<Self::Item> {
        let text = self.text.as_bytes();
        if text.get(self.at).is_none_or(|b| *b == b']') {
            return None;
        }
        let entry = self.at..end_of(text, self.at);
        self.at = entry.end + usize::from(text.get(entry.end) == Some(&b','));
        Some(entry)
    }
}

/// The entries of the list that starts at `at`; None when none does.
pub fn entries(text: &str, at: usize) -> Option<Entries<'_>> {
    let is_list = text.as_bytes().get(at) == Some(&b'[');
    is_list.then_some(Entries { text, at: at + 1 })
}

/// The place of `value[name]` in the object that starts at `at`; `name` is a plain ASCII word.
pub fn place_of(text: &str, at: usize, name: &str) -> Option<Range<usize>> {
    members(text, at)?
        .find(|(key, _)| &text[key.start + 1..key.end - 1] == name)
        .map(|(_, value)| value)
}

/// `value?.[name]`: None when it is undefined, or the value is no object.
pub fn member<'a>(value: &'a str, name: &str) -> Option<&'a str> {
    place_of(value, 0, name).map(|place| &value[place])
}

pub fn is_list(value: &str) -> bool {
    value.starts_with('[')
}

/// Whether JavaScript takes the value as true.
pub fn is_truthy(value: &str) -> bool {
    !matches!(value, "null" | "false" | "0" | "\"\"")
}

/// `String(value)` of a text, a number or a boolean; None for others. Half a surrogate pair gives None.
pub fn plain_text(value: &str) -> Option<String> {
    match value.as_bytes().first()? {
        b'"' => serde_json::from_str(value).ok(),
        b'[' | b'{' => None,
        _ => Some(value.to_string()),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn read(text: &str) -> String {
        read_body(text.into()).unwrap().to_string()
    }

    #[test]
    fn answers_read_as_javascript_reads_them() {
        for (text, want) in [
            (
                r#" {"b":1.50,"2":[1e3,-0],"a":"\/"} "#,
                r#"{"2":[1000,0],"b":1.5,"a":"/"}"#,
            ),
            ("\u{feff}[]", "[]"),
            ("17", "17"),
            ("", r#""""#),
            (" ", r#"" ""#),
            ("1,2", r#""1,2""#),
            ("1],[2", r#""1],[2""#),
            ("],[", r#""],[""#),
            ("[1]]", r#""[1]]""#),
            ("{} {}", r#""{} {}""#),
            ("<a b=\"c\">\u{7}\n", r#""<a b=\"c\">\u0007\n""#),
            (r#"{"a":1,"b":2,"a":3}"#, r#"{"a":3,"b":2}"#),
        ] {
            assert_eq!(read(text), want, "{text}");
        }
    }

    #[test]
    fn values_are_found_by_their_place() {
        let text = r#"{"a]":"}\"","js":{"data":[1,{"x":[2,"],"]},[]],"n":0},"last":null}"#;
        let js = member(text, "js").unwrap();
        assert_eq!(js, r#"{"data":[1,{"x":[2,"],"]},[]],"n":0}"#);
        assert_eq!(member(text, "last"), Some("null"));
        assert_eq!(member(text, "data"), None);
        assert_eq!(member("[1]", "js"), None);
        assert_eq!(member("\"js\"", "js"), None);
        let data = member(js, "data").unwrap();
        let found: Vec<&str> = entries(data, 0).unwrap().map(|e| &data[e]).collect();
        assert_eq!(found, ["1", r#"{"x":[2,"],"]}"#, "[]"]);
        assert_eq!(entries("[]", 0).unwrap().count(), 0);
        assert_eq!(members("{}", 0).unwrap().count(), 0);
        assert_eq!(plain_text(r#""a\n""#).as_deref(), Some("a\n"));
        assert_eq!(plain_text("7.5").as_deref(), Some("7.5"));
        assert_eq!(plain_text("[1]"), None);
        assert!(is_truthy("{}") && is_truthy("\"0\"") && !is_truthy("0"));
    }
}
