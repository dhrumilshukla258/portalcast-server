//! JSON text as JavaScript would send it back: `JSON.stringify(JSON.parse(text))`, for values
//! Node stored and returns as they are (a JSON column such as users.preferences).
//!
//! Written without a JSON library, so the key order is kept as given, then reordered as
//! JavaScript orders an object's keys: whole-number keys ("0", "17") first, ascending, then the
//! rest in the order written; a key given twice keeps its first place and takes the last value.
//! Half a surrogate pair (a text cut in the middle of an emoji) stays the escape it is, `\ud83d`.
//! None: text that is not JSON, or lists and objects deeper than `MAX_DEPTH`.

use crate::js_number::js_number;
use serde_json::Value;

/// Keys up to this are array indexes, which JavaScript orders first.
const MAX_INDEX: u64 = u32::MAX as u64 - 1;
/// Deeper than this is not read (no deep recursion here).
const MAX_DEPTH: usize = 64;

/// A text as a JSON string (JSON.stringify of it).
pub fn json_str(s: &str) -> String {
    serde_json::to_string(s).unwrap_or_default()
}

pub fn restringify(text: &str) -> Option<String> {
    let mut reader = Reader {
        bytes: text.as_bytes(),
        at: 0,
    };
    reader.space();
    let out = reader.value(0)?;
    reader.space();
    (reader.at == reader.bytes.len()).then_some(out)
}

/// The value of a JSON text to look into, not to write back: half a surrogate pair, which no `String` holds and
/// serde_json refuses, is U+FFFD in it.
pub fn value_of(text: &str) -> serde_json::Result<Value> {
    serde_json::from_str(text).or_else(|error| match halves_shown(text) {
        Some(text) => serde_json::from_str(&text),
        None => Err(error),
    })
}

/// The JSON text with an escaped U+FFFD for each half of a surrogate pair; None when it has none.
fn halves_shown(text: &str) -> Option<String> {
    let unit = |at: usize| {
        let digits = text.get(at..at + 6)?.strip_prefix("\\u")?;
        u32::from_str_radix(digits, 16).ok()
    };
    let mut out = String::new();
    let (mut from, mut at) = (0, 0);
    while let Some(next) = text[at..].find('\\') {
        at += next;
        match unit(at) {
            Some(0xd800..=0xdbff) if matches!(unit(at + 6), Some(0xdc00..=0xdfff)) => at += 12,
            Some(0xd800..=0xdfff) => {
                out.push_str(&text[from..at]);
                out.push_str("\\ufffd");
                at += 6;
                from = at;
            }
            // The backslash and what it escapes, one character of any length.
            _ => at += 1 + text[at + 1..].chars().next().map_or(0, char::len_utf8),
        }
    }
    (from > 0).then(|| out + &text[from..])
}

/// `String(value)` of a member as `JSON.stringify` wrote it; an absent one is "undefined". Half a surrogate
/// pair (a title a provider cut in the middle of an emoji) is U+FFFD, which looks the same. None: it is not
/// JSON.
pub fn js_string(raw: Option<&str>) -> Option<String> {
    let Some(raw) = raw else {
        return Some("undefined".into());
    };
    match raw.as_bytes().first()? {
        b'"' => serde_json::from_str(raw).ok().or_else(|| other_text(raw)),
        b'{' | b'[' => other_text(raw),
        _ => Some(raw.into()),
    }
}

fn other_text(raw: &str) -> Option<String> {
    let mut out = Vec::new();
    crate::catalog_build_json::push_js_text(raw.as_bytes(), &mut out).ok()?;
    String::from_utf8(out).ok()
}

/// Whether the value is one JavaScript treats as false (`x || {}` takes the `{}`):
/// null, false, 0, "".
pub fn falsy(restringified: &str) -> bool {
    matches!(restringified, "null" | "false" | "0" | "\"\"")
}

struct Reader<'a> {
    bytes: &'a [u8],
    at: usize,
}

impl Reader<'_> {
    fn space(&mut self) {
        while let Some(b' ' | b'\t' | b'\n' | b'\r') = self.bytes.get(self.at) {
            self.at += 1;
        }
    }

    fn eat(&mut self, word: &[u8]) -> Option<()> {
        self.bytes[self.at..]
            .starts_with(word)
            .then(|| self.at += word.len())
    }

    fn value(&mut self, depth: usize) -> Option<String> {
        if depth > MAX_DEPTH {
            return None;
        }
        match *self.bytes.get(self.at)? {
            b'{' => self.object(depth),
            b'[' => self.array(depth),
            b'"' => self.string().map(|(raw, _)| raw),
            b't' => self.eat(b"true").map(|()| "true".into()),
            b'f' => self.eat(b"false").map(|()| "false".into()),
            b'n' => self.eat(b"null").map(|()| "null".into()),
            _ => self.number(),
        }
    }

    /// Passes over digits: how many.
    fn digits(&mut self) -> usize {
        let start = self.at;
        while self.bytes.get(self.at).is_some_and(u8::is_ascii_digit) {
            self.at += 1;
        }
        self.at - start
    }

    /// A number as JavaScript writes it: the fewest digits that give it back, with an exponent
    /// where it is very small or large; one past what it can hold is null.
    fn number(&mut self) -> Option<String> {
        let start = self.at;
        if self.bytes.get(self.at) == Some(&b'-') {
            self.at += 1;
        }
        let first = self.bytes.get(self.at) == Some(&b'0');
        let whole = self.digits();
        if whole == 0 || (whole > 1 && first) {
            return None;
        }
        if self.bytes.get(self.at) == Some(&b'.') {
            self.at += 1;
            if self.digits() == 0 {
                return None;
            }
        }
        if let Some(b'e' | b'E') = self.bytes.get(self.at) {
            self.at += 1;
            if let Some(b'+' | b'-') = self.bytes.get(self.at) {
                self.at += 1;
            }
            if self.digits() == 0 {
                return None;
            }
        }
        let text = std::str::from_utf8(&self.bytes[start..self.at]).ok()?;
        // Up to 15 digits and nothing else: written as it stands.
        let bare = text.strip_prefix('-').unwrap_or(text);
        if bare.len() == whole && whole <= 15 && text != "-0" {
            return Some(text.into());
        }
        let n: f64 = text.parse().ok()?;
        Some(js_number(n).unwrap_or_else(|| "null".into()))
    }

    /// The four digits of a `\u` escape.
    fn hex(&mut self) -> Option<u32> {
        let digits = self.bytes.get(self.at..self.at + 4)?;
        self.at += 4;
        digits.iter().try_fold(0, |n, digit| {
            Some(n * 16 + char::from(*digit).to_digit(16)?)
        })
    }

    /// The character of a `\u` escape, or of the two of a surrogate pair. Err: half a pair, its number.
    fn escaped(&mut self) -> Option<Result<char, u32>> {
        let code = self.hex()?;
        let after = self.at;
        if (0xd800..0xdc00).contains(&code)
            && self.eat(b"\\u").is_some()
            && let Some(low @ 0xdc00..=0xdfff) = self.hex()
        {
            return char::from_u32(0x10000 + ((code - 0xd800) << 10) + (low - 0xdc00)).map(Ok);
        }
        // What follows is an escape of its own.
        self.at = after;
        Some(char::from_u32(code).ok_or(code))
    }

    /// A string as JavaScript writes it, and its text (U+FFFD for half a surrogate pair).
    fn string(&mut self) -> Option<(String, String)> {
        self.at += 1;
        let mut text = String::new();
        // What is written up to the last half of a pair, and where the text goes on after it.
        let (mut written, mut from) = (String::new(), 0);
        loop {
            // One character: checking the whole rest each time would take the square of its length.
            let first = *self.bytes.get(self.at)?;
            let len = match first {
                0..=0x7f => 1,
                0xc0..=0xdf => 2,
                0xe0..=0xef => 3,
                _ => 4,
            };
            let one = self.bytes.get(self.at..self.at + len)?;
            let c = std::str::from_utf8(one).ok()?.chars().next()?;
            self.at += c.len_utf8();
            match c {
                '"' => break,
                '\\' => {
                    let e = *self.bytes.get(self.at)?;
                    self.at += 1;
                    let c = match e {
                        b'"' | b'\\' | b'/' => char::from(e),
                        b'b' => '\u{8}',
                        b'f' => '\u{c}',
                        b'n' => '\n',
                        b'r' => '\r',
                        b't' => '\t',
                        b'u' => match self.escaped()? {
                            Ok(c) => c,
                            Err(half) => {
                                // The opening quote with the first of them only.
                                let before = json_str(&text[from..]);
                                let start = usize::from(from > 0);
                                written.push_str(&before[start..before.len() - 1]);
                                written.push_str(&format!("\\u{half:04x}"));
                                text.push(char::REPLACEMENT_CHARACTER);
                                from = text.len();
                                continue;
                            }
                        },
                        _ => return None,
                    };
                    text.push(c);
                }
                c if (c as u32) < 0x20 => return None,
                c => text.push(c),
            }
        }
        if from == 0 {
            return Some((json_str(&text), text));
        }
        written.push_str(&json_str(&text[from..])[1..]);
        Some((written, text))
    }

    fn array(&mut self, depth: usize) -> Option<String> {
        self.at += 1;
        let mut out = String::from("[");
        self.space();
        if self.eat(b"]").is_some() {
            return Some("[]".into());
        }
        loop {
            self.space();
            out.push_str(&self.value(depth + 1)?);
            self.space();
            match *self.bytes.get(self.at)? {
                b',' => out.push(','),
                b']' => break,
                _ => return None,
            }
            self.at += 1;
        }
        self.at += 1;
        out.push(']');
        Some(out)
    }

    fn object(&mut self, depth: usize) -> Option<String> {
        self.at += 1;
        let mut members: Vec<(String, String, String)> = Vec::new();
        self.space();
        if self.eat(b"}").is_none() {
            loop {
                self.space();
                if self.bytes.get(self.at) != Some(&b'"') {
                    return None;
                }
                let (raw, text) = self.string()?;
                self.space();
                self.eat(b":")?;
                self.space();
                let value = self.value(depth + 1)?;
                // By what is written: the texts of two halves look alike.
                match members.iter_mut().find(|(r, _, _)| *r == raw) {
                    Some(member) => member.2 = value,
                    None => members.push((raw, text, value)),
                }
                self.space();
                match *self.bytes.get(self.at)? {
                    b',' => self.at += 1,
                    b'}' => {
                        self.at += 1;
                        break;
                    }
                    _ => return None,
                }
            }
        }
        let index = |key: &str| -> Option<u64> {
            let canonical =
                key == "0" || (!key.starts_with('0') && key.bytes().all(|b| b.is_ascii_digit()));
            if !canonical || key.is_empty() || key.len() > 10 {
                return None;
            }
            key.parse().ok().filter(|n| *n <= MAX_INDEX)
        };
        // Stable: the other keys keep the order they were written in.
        members.sort_by_key(|(_, text, _)| index(text).map_or((1, 0), |n| (0, n)));
        let mut out = String::from("{");
        for (i, (raw, _, value)) in members.iter().enumerate() {
            if i > 0 {
                out.push(',');
            }
            out.push_str(raw);
            out.push(':');
            out.push_str(value);
        }
        out.push('}');
        Some(out)
    }
}

/// An object as JavaScript's spread changes it (`{ ...item, name }`), from text JSON.stringify
/// wrote (each value is kept exactly as written: it is already JavaScript's form). A key set
/// again keeps its place; a new key goes last; `None` is `undefined` (kept in place, not
/// written). Written with whole-number keys first, as JavaScript orders them.
#[derive(Clone, Debug, PartialEq)]
pub struct JsObject {
    /// (key as written, key, value as written or None for undefined)
    members: Vec<(String, String, Option<String>)>,
}

impl JsObject {
    /// None when `text` is not an object.
    pub fn from_js(text: &str) -> Option<JsObject> {
        let bytes = text.as_bytes();
        let mut r = Reader { bytes, at: 0 };
        r.space();
        if bytes.get(r.at) != Some(&b'{') {
            return None;
        }
        r.at += 1;
        let mut members = Vec::new();
        r.space();
        if r.eat(b"}").is_none() {
            loop {
                r.space();
                if bytes.get(r.at) != Some(&b'"') {
                    return None;
                }
                let (raw, key) = r.string()?;
                r.space();
                r.eat(b":")?;
                r.space();
                let start = r.at;
                r.skip(0)?;
                members.push((raw, key, Some(text[start..r.at].to_string())));
                r.space();
                match *bytes.get(r.at)? {
                    b',' => r.at += 1,
                    b'}' => {
                        r.at += 1;
                        break;
                    }
                    _ => return None,
                }
            }
        }
        r.space();
        (r.at == bytes.len()).then_some(JsObject { members })
    }

    /// The value as written; None when absent or undefined.
    pub fn get(&self, key: &str) -> Option<&str> {
        self.members
            .iter()
            .find(|(_, k, _)| k == key)
            .and_then(|(_, _, v)| v.as_deref())
    }

    /// Whether the key is present (undefined counts, as `"key" in item`).
    #[cfg(test)]
    fn has(&self, key: &str) -> bool {
        self.members.iter().any(|(_, k, _)| k == key)
    }

    /// `{ ...self, [key]: value }`; `value` is JSON text, None for undefined.
    pub fn set(&mut self, key: &str, value: Option<String>) {
        match self.members.iter_mut().find(|(_, k, _)| k == key) {
            Some(m) => m.2 = value,
            None => self.members.push((
                serde_json::to_string(key).unwrap_or_default(),
                key.to_string(),
                value,
            )),
        }
    }

    /// `const { [key]: _, ...rest } = self`.
    pub fn remove(&mut self, key: &str) {
        self.members.retain(|(_, k, _)| k != key);
    }

    /// JSON.stringify of the object.
    pub fn to_json(&self) -> String {
        let index = |key: &str| -> Option<u64> {
            let canonical =
                key == "0" || (!key.starts_with('0') && key.bytes().all(|b| b.is_ascii_digit()));
            if !canonical || key.is_empty() || key.len() > 10 {
                return None;
            }
            key.parse().ok().filter(|n| *n <= MAX_INDEX)
        };
        let mut members: Vec<&(String, String, Option<String>)> = self.members.iter().collect();
        members.sort_by_key(|(_, text, _)| index(text).map_or((1, 0), |n| (0, n)));
        let mut out = String::from("{");
        for (raw, _, value) in members {
            let Some(value) = value else { continue };
            if out.len() > 1 {
                out.push(',');
            }
            out.push_str(raw);
            out.push(':');
            out.push_str(value);
        }
        out.push('}');
        out
    }
}

impl Reader<'_> {
    /// Passes over one value written by JSON.stringify (no checks beyond its bounds).
    fn skip(&mut self, depth: usize) -> Option<()> {
        if depth > MAX_DEPTH {
            return None;
        }
        match *self.bytes.get(self.at)? {
            b'"' => {
                self.at += 1;
                loop {
                    match *self.bytes.get(self.at)? {
                        b'\\' => self.at += 2,
                        b'"' => {
                            self.at += 1;
                            return Some(());
                        }
                        _ => self.at += 1,
                    }
                }
            }
            open @ (b'{' | b'[') => {
                let close = if open == b'{' { b'}' } else { b']' };
                self.at += 1;
                self.space();
                if self.eat(&[close]).is_some() {
                    return Some(());
                }
                loop {
                    self.space();
                    self.skip(depth + 1)?;
                    self.space();
                    match *self.bytes.get(self.at)? {
                        b',' | b':' => self.at += 1,
                        c if c == close => {
                            self.at += 1;
                            return Some(());
                        }
                        _ => return None,
                    }
                }
            }
            _ => {
                let start = self.at;
                while let Some(b) = self.bytes.get(self.at) {
                    if matches!(b, b',' | b'}' | b']' | b':' | b' ' | b'\t' | b'\n' | b'\r') {
                        break;
                    }
                    self.at += 1;
                }
                (self.at > start).then_some(())
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn values_come_back_as_javascript_writes_them() {
        for (text, want) in [
            (
                r#"{"a":1,"b":[1,"x",null,true,false],"c":{}}"#,
                Some(r#"{"a":1,"b":[1,"x",null,true,false],"c":{}}"#),
            ),
            (" { \"a\" : [ 1 , 2 ] } ", Some(r#"{"a":[1,2]}"#)),
            (
                r#"{"b":1,"10":2,"2":3,"01":4}"#,
                Some(r#"{"2":3,"10":2,"b":1,"01":4}"#),
            ),
            (
                r#"{"4294967295":1,"4294967294":2}"#,
                Some(r#"{"4294967294":2,"4294967295":1}"#),
            ),
            ("\"é\\u0001\\n\u{2028}\"", Some("\"é\\u0001\\n\u{2028}\"")),
            // Recorded from Node: JSON.stringify(JSON.parse(..)).
            (r#"{"a":1.50}"#, Some(r#"{"a":1.5}"#)),
            ("[0.1,-3.140,1.0,0.000001]", Some("[0.1,-3.14,1,0.000001]")),
            ("[0.30000000000000004]", Some("[0.30000000000000004]")),
            ("[123456789.123456789]", Some("[123456789.12345679]")),
            ("[9007199254740993.5]", Some("[9007199254740994]")),
            (
                "[0.0000001,-0.0,1.5e3,1e999,9007199254740993,-0,1E-7,1e21,-1e999]",
                Some("[1e-7,0,1500,null,9007199254740992,0,1e-7,1e+21,null]"),
            ),
            (
                "[12345678901234567890123]",
                Some("[1.2345678901234568e+22]"),
            ),
            ("[1.]", None),
            ("[1e]", None),
            ("[1e+]", None),
            ("[.5]", None),
            ("[01]", None),
            ("[-]", None),
            (
                r#"{"a":-9007199254740991}"#,
                Some(r#"{"a":-9007199254740991}"#),
            ),
            (r#""\/""#, Some(r#""/""#)),
            (r#""\u0041""#, Some(r#""A""#)),
            (r#""\u000A""#, Some(r#""\n""#)),
            (r#""\u001F""#, Some(r#""\u001f""#)),
            (r#""\u007f\uD83D\ude00""#, Some("\"\u{7f}\u{1f600}\"")),
            // Half a surrogate pair.
            (r#""\uD83D""#, Some(r#""\ud83d""#)),
            (r#""a\"\ud800\u0041\n""#, Some(r#""a\"\ud800A\n""#)),
            (r#""\ude00é\ud83d""#, Some(r#""\ude00é\ud83d""#)),
            (r#""\ud83d\ud83d\ude00""#, Some("\"\\ud83d\u{1f600}\"")),
            (r#""\ud83d\\ude00""#, Some(r#""\ud83d\\ude00""#)),
            (
                r#"{"\ud800":1,"\ud801":2,"\uD800":3}"#,
                Some(r#"{"\ud800":3,"\ud801":2}"#),
            ),
            (r#""\ud800\u00""#, None),
            (r#""\ud80""#, None),
            (r#""\u+041""#, None),
            (r#""\x""#, None),
            (r#"{"a":1,"b":2,"\u0061":3}"#, Some(r#"{"a":3,"b":2}"#)),
            ("not json", None),
            ("{\"a\":1} x", None),
            ("[1,]", None),
        ] {
            assert_eq!(restringify(text).as_deref(), want, "{text}");
        }
        assert!(falsy(&restringify("null").unwrap()));
        assert!(falsy(&restringify("\"\"").unwrap()));
        assert!(!falsy(&restringify("{}").unwrap()));
    }

    #[test]
    fn half_a_surrogate_pair_is_looked_past() {
        for (text, want) in [
            (r#"{"a":"x\ud83d","b":2}"#, "{\"a\":\"x\u{fffd}\",\"b\":2}"),
            (
                r#""\uDE00\ud83d\ude00\uD83D""#,
                "\"\u{fffd}\u{1f600}\u{fffd}\"",
            ),
            (r#""\\ud83d \ud83d""#, "\"\\\\ud83d \u{fffd}\""),
        ] {
            assert_eq!(value_of(text).unwrap().to_string(), want, "{text}");
        }
        for text in [
            r#"{"a":"\ud83d""#,
            r#""\é\ud83d""#,
            r#""\u+83d""#,
            "\"\\",
            "x",
        ] {
            assert!(value_of(text).is_err(), "{text}");
        }
        // Written back as it was, by an object that is changed too.
        let mut o = JsObject::from_js(r#"{"t":"x\ud83d","\ud800":1}"#).unwrap();
        o.set("n", Some("1".into()));
        assert_eq!(o.to_json(), r#"{"t":"x\ud83d","\ud800":1,"n":1}"#);
    }

    #[test]
    fn spread_changes_objects_as_javascript_does() {
        let mut o =
            JsObject::from_js(r#"{"num":1,"name":"Zeta","rating":7.25,"n":{"a":[1,"}"]},"7":"x"}"#)
                .unwrap();
        assert_eq!(o.get("rating"), Some("7.25"));
        assert_eq!(o.get("n"), Some(r#"{"a":[1,"}"]}"#));
        o.set("name", Some("\"Neo\"".into()));
        o.set("id", Some("\"1\"".into()));
        o.set("gone", None);
        o.set("2", Some("2".into()));
        assert!(o.has("gone") && o.get("gone").is_none());
        o.remove("num");
        assert_eq!(
            o.to_json(),
            r#"{"2":2,"7":"x","name":"Neo","rating":7.25,"n":{"a":[1,"}"]},"id":"1"}"#
        );
        assert_eq!(JsObject::from_js("{}").unwrap().to_json(), "{}");
        for not in ["null", "[1]", "\"x\"", "{", r#"{"a":1"#, r#"{"a":1}x"#] {
            assert!(JsObject::from_js(not).is_none(), "{not}");
        }
    }
}
