//! JSON text as JavaScript would send it back: `JSON.stringify(JSON.parse(text))`, for values
//! Node stored and returns as they are (a JSON column such as users.preferences).
//!
//! Written without a JSON library, so the key order is kept as given, then reordered as
//! JavaScript orders an object's keys: whole-number keys ("0", "17") first, ascending, then the
//! rest in the order written. Anything this cannot write exactly as JavaScript would is None
//! (the request goes to Node): a number that is not a plain whole number JavaScript holds
//! exactly, a key given twice, a lone surrogate, an escape JavaScript would write another way,
//! or text that is not JSON.

/// The largest whole number a JavaScript number holds exactly.
const MAX_SAFE: u64 = (1 << 53) - 1;
/// Keys up to this are array indexes, which JavaScript orders first.
const MAX_INDEX: u64 = u32::MAX as u64 - 1;
/// Deeper than this is left to Node (no deep recursion here).
const MAX_DEPTH: usize = 64;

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

    /// Only `-?(0|[1-9][0-9]*)` within JavaScript's exact range, and never -0.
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
        // A fraction or exponent: JavaScript may write it differently.
        if let Some(b'.' | b'e' | b'E') = self.bytes.get(self.at) {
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
            let rest = std::str::from_utf8(&self.bytes[self.at..]).ok()?;
            let c = rest.chars().next()?;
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
            (r#"{"a":1.5}"#, None),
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
}
