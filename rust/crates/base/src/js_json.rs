//! JSON text as JavaScript would send it back: `JSON.stringify(JSON.parse(text))`, for values
//! Node stored and returns as they are (a JSON column such as users.preferences).
//!
//! Written without a JSON library, so the key order is kept as given, then reordered as
//! JavaScript orders an object's keys: whole-number keys ("0", "17") first, ascending, then the
//! rest in the order written. Anything this cannot write exactly as JavaScript would is None
//! (the request goes to Node): a number with an exponent, or a whole one past what JavaScript holds
//! exactly, a key given twice, a lone surrogate, an escape JavaScript would write another way,
//! or text that is not JSON.

/// The largest whole number a JavaScript number holds exactly.
const MAX_SAFE: u64 = (1 << 53) - 1;
/// Keys up to this are array indexes, which JavaScript orders first.
const MAX_INDEX: u64 = u32::MAX as u64 - 1;
/// Deeper than this is left to Node (no deep recursion here).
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

    /// `-?(0|[1-9][0-9]*)` within JavaScript's exact range, never -0; or a fraction, written as
    /// JavaScript writes the number: the fewest digits that give it back, as Rust's Display does
    /// too. Not an exponent, nor a fraction so small or large that JavaScript writes one.
    fn number(&mut self) -> Option<String> {
        let start = self.at;
        if self.bytes.get(self.at) == Some(&b'-') {
            self.at += 1;
        }
        let digits = self.at;
        while self.bytes.get(self.at).is_some_and(u8::is_ascii_digit) {
            self.at += 1;
        }
        let text = std::str::from_utf8(&self.bytes[digits..self.at]).ok()?;
        if text.is_empty() || (text.len() > 1 && text.starts_with('0')) {
            return None;
        }
        if self.bytes.get(self.at) == Some(&b'.') {
            self.at += 1;
            let fraction = self.at;
            while self.bytes.get(self.at).is_some_and(u8::is_ascii_digit) {
                self.at += 1;
            }
            let more = matches!(self.bytes.get(self.at), Some(b'e' | b'E'));
            if self.at == fraction || more {
                return None;
            }
            let n: f64 = std::str::from_utf8(&self.bytes[start..self.at])
                .ok()?
                .parse()
                .ok()?;
            return (1e-6..1e21).contains(&n.abs()).then(|| n.to_string());
        }
        if let Some(b'e' | b'E') = self.bytes.get(self.at) {
            return None;
        }
        let n: u64 = text.parse().ok()?;
        if n > MAX_SAFE || (n == 0 && digits != start) {
            return None;
        }
        Some(
            std::str::from_utf8(&self.bytes[start..self.at])
                .ok()?
                .to_string(),
        )
    }

    /// A string as JavaScript writes it, and its text. Escapes are kept only where JavaScript
    /// writes the same one.
    fn string(&mut self) -> Option<(String, String)> {
        self.at += 1;
        let mut raw = String::from("\"");
        let mut text = String::new();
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
                    let (escape, ch) = match e {
                        b'"' => ("\\\"", '"'),
                        b'\\' => ("\\\\", '\\'),
                        b'b' => ("\\b", '\u{8}'),
                        b'f' => ("\\f", '\u{c}'),
                        b'n' => ("\\n", '\n'),
                        b'r' => ("\\r", '\r'),
                        b't' => ("\\t", '\t'),
                        b'u' => {
                            let hex =
                                std::str::from_utf8(self.bytes.get(self.at..self.at + 4)?).ok()?;
                            self.at += 4;
                            let code = u32::from_str_radix(hex, 16).ok()?;
                            // JavaScript writes \u only for control characters without a short
                            // form, in lower case; anything else would come back as itself.
                            let short = matches!(code, 0x08 | 0x09 | 0x0a | 0x0c | 0x0d);
                            if code >= 0x20 || short || hex != format!("{code:04x}") {
                                return None;
                            }
                            raw.push_str("\\u");
                            raw.push_str(hex);
                            text.push(char::from_u32(code)?);
                            continue;
                        }
                        // "\/" comes back as "/".
                        _ => return None,
                    };
                    raw.push_str(escape);
                    text.push(ch);
                }
                c if (c as u32) < 0x20 => return None,
                c => {
                    raw.push(c);
                    text.push(c);
                }
            }
        }
        raw.push('"');
        Some((raw, text))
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
                if members.iter().any(|(_, t, _)| *t == text) {
                    return None;
                }
                members.push((raw, text, value));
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
            ("[0.0000001]", None),
            ("[-0.0]", None),
            ("[1.5e3]", None),
            ("[1.]", None),
            (r#"{"a":1e3}"#, None),
            (r#"{"a":-0}"#, None),
            (r#"{"a":9007199254740992}"#, None),
            (
                r#"{"a":-9007199254740991}"#,
                Some(r#"{"a":-9007199254740991}"#),
            ),
            (r#""\/""#, None),
            (r#""\u0041""#, None),
            (r#""\u000A""#, None),
            (r#""\u001F""#, None),
            (r#""\ud800""#, None),
            (r#"{"a":1,"a":2}"#, None),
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
