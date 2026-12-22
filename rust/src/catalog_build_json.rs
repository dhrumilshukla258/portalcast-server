//! JavaScript's values for the catalog build (catalog_build.rs): a cached category list read entry by
//! entry as `JSON.parse` reads it, each value written as `JSON.stringify` writes it, and the number,
//! text and date conversions builder.ts uses. js_json.rs does this for small answers and leaves odd
//! JSON to Node; a build can't leave one entry out, so this takes all JSON: exponents, a key given
//! twice, any escape, half surrogate pairs.
//!
//! A list is never held whole: it is unpacked in pieces and one entry is in memory at a time.
//! What can't be matched for certain is an error, which ends the build: Node then builds.

use flate2::{Decompress, FlushDecompress, Status};
use std::cmp::Ordering;
use std::collections::HashMap;
use std::io::Write;
use std::ops::Range;

/// A list is unpacked this many bytes at a time (more when one entry is longer).
const PIECE: usize = 128 << 10;
/// Deeper than this is left to Node.
const MAX_DEPTH: usize = 200;
/// Past this many keys, a key given twice is looked for with a table.
const FEW_KEYS: usize = 24;

/// Why a value could not be read.
#[derive(Debug, PartialEq)]
enum Bad {
    /// The piece ends inside it: read on.
    End,
    /// Not JSON: `JSON.parse` throws.
    Syntax,
    /// JSON whose JavaScript form is not certain here.
    Odd(&'static str),
}

/// A cached list as it is stored.
pub enum Stored<'a> {
    Text(&'a [u8]),
    Deflated(&'a [u8]),
}

/// One entry of a list, in the form `JSON.stringify` gives it.
#[derive(Default)]
pub struct Item {
    /// A plain object; else `text` is the whole value.
    pub object: bool,
    text: Vec<u8>,
    members: Vec<Member>,
}

/// A key and its value: their places in the text.
#[derive(Clone)]
struct Member {
    key: Range<usize>,
    value: Range<usize>,
}

impl Item {
    /// `JSON.stringify(item)` of an entry that is not a plain object.
    pub fn whole(&self) -> &[u8] {
        &self.text
    }

    /// `JSON.stringify(Object.keys(item))`, into `out`.
    pub fn shape(&self, out: &mut Vec<u8>) {
        out.clear();
        out.push(b'[');
        for (i, m) in self.members.iter().enumerate() {
            if i > 0 {
                out.push(b',');
            }
            out.extend_from_slice(&self.text[m.key.clone()]);
        }
        out.push(b']');
    }

    /// How many keys it has.
    pub fn count(&self) -> usize {
        self.members.len()
    }

    /// Each value, in the order of `Object.keys`.
    pub fn values(&self) -> impl Iterator<Item = &[u8]> {
        self.members.iter().map(|m| &self.text[m.value.clone()])
    }

    /// `item?.[name]` for a plain ASCII name: None when it is undefined.
    pub fn get(&self, name: &str) -> Option<&[u8]> {
        self.members.iter().find_map(|m| {
            let key = &self.text[m.key.start + 1..m.key.end - 1];
            (key == name.as_bytes()).then(|| &self.text[m.value.clone()])
        })
    }
}

/// Gives every entry of a stored list to `each`. Ok(false): not a JSON list, which Node passes over;
/// `each` may have had its first entries by then.
pub fn each_item(
    stored: Stored,
    each: &mut dyn FnMut(&Item) -> Result<(), String>,
) -> Result<bool, String> {
    let mut pieces = Pieces::new(stored)?;
    // `[`, then the end or the first entry.
    let empty = match pieces.step(|j| {
        j.space();
        if j.peek()? != b'[' {
            return Err(Bad::Syntax);
        }
        j.at += 1;
        j.space();
        if j.peek()? == b']' {
            j.at += 1;
            return Ok(true);
        }
        Ok(false)
    })? {
        Some(empty) => empty,
        None => return Ok(false),
    };
    let mut item = Item::default();
    let mut more = !empty;
    while more {
        let read = pieces.step(|j| {
            j.item(&mut item)?;
            j.space();
            let next = j.peek()?;
            j.at += 1;
            match next {
                b',' => Ok(true),
                b']' => Ok(false),
                _ => Err(Bad::Syntax),
            }
        })?;
        match read {
            Some(next) => more = next,
            None => return Ok(false),
        }
        each(&item)?;
    }
    // Nothing but space may follow.
    let end = pieces.step(|j| {
        j.space();
        match j.peek() {
            Ok(_) => Err(Bad::Syntax),
            Err(Bad::Syntax) => Ok(()), // the end of the text
            Err(e) => Err(e),
        }
    })?;
    Ok(end.is_some())
}

/// The text of a list, a piece at a time.
struct Pieces<'a> {
    /// All of it, when it is stored as text.
    text: Option<&'a [u8]>,
    packed: &'a [u8],
    inflate: Decompress,
    held: Vec<u8>,
    at: usize,
    last: bool,
}

impl<'a> Pieces<'a> {
    fn new(stored: Stored<'a>) -> Result<Pieces<'a>, String> {
        let (text, packed) = match stored {
            Stored::Text(t) => (Some(t), &[][..]),
            Stored::Deflated(b) => (None, b),
        };
        let mut p = Pieces {
            text,
            packed,
            inflate: Decompress::new(true),
            held: Vec::new(),
            at: 0,
            last: text.is_some(),
        };
        if !p.last {
            p.more()?;
        }
        Ok(p)
    }

    /// Runs one step from where the last ended, reading on while the piece is too short for it.
    /// None: not JSON (the rest of a packed list is still checked: Node unpacks it whole first).
    fn step<T>(
        &mut self,
        mut f: impl FnMut(&mut Json) -> Result<T, Bad>,
    ) -> Result<Option<T>, String> {
        loop {
            let mut j = Json {
                b: self.text.unwrap_or(&self.held),
                at: self.at,
                last: self.last,
            };
            match f(&mut j) {
                Ok(v) => {
                    self.at = j.at;
                    return Ok(Some(v));
                }
                Err(Bad::End) => self.more()?,
                Err(Bad::Syntax) => {
                    while !self.last {
                        self.at = self.held.len();
                        self.more()?;
                    }
                    return Ok(None);
                }
                Err(Bad::Odd(why)) => return Err(format!("a list entry with {why}")),
            }
        }
    }

    /// Unpacks the next piece, dropping what has been read.
    fn more(&mut self) -> Result<(), String> {
        self.held.drain(..self.at);
        self.at = 0;
        let from = self.held.len();
        let to = from + PIECE.max(from);
        self.held.resize(to, 0);
        let mut done = from;
        while done < to && !self.last {
            let (read, wrote) = (self.inflate.total_in(), self.inflate.total_out());
            let status = self
                .inflate
                .decompress(self.packed, &mut self.held[done..to], FlushDecompress::None)
                .map_err(|e| format!("a cached list that does not unpack: {e}"))?;
            let read = (self.inflate.total_in() - read) as usize;
            let wrote = (self.inflate.total_out() - wrote) as usize;
            self.packed = &self.packed[read..];
            done += wrote;
            match status {
                Status::StreamEnd => self.last = true,
                _ if read == 0 && wrote == 0 => return Err("a cached list cut short".into()),
                _ => {}
            }
        }
        self.held.truncate(done);
        Ok(())
    }
}

/// A reader over the piece at hand.
struct Json<'a> {
    b: &'a [u8],
    at: usize,
    /// The piece ends where the text does.
    last: bool,
}

impl Json<'_> {
    fn short(&self) -> Bad {
        if self.last { Bad::Syntax } else { Bad::End }
    }

    fn peek(&self) -> Result<u8, Bad> {
        self.b.get(self.at).copied().ok_or_else(|| self.short())
    }

    fn space(&mut self) {
        while let Some(b' ' | b'\t' | b'\n' | b'\r') = self.b.get(self.at) {
            self.at += 1;
        }
    }

    fn item(&mut self, item: &mut Item) -> Result<(), Bad> {
        item.text.clear();
        item.members.clear();
        self.space();
        item.object = self.peek()? == b'{';
        if item.object {
            self.members(0, &mut item.text, &mut item.members)?;
            settle(&item.text, &mut item.members);
            return Ok(());
        }
        self.value(0, &mut item.text)
    }

    fn value(&mut self, depth: usize, out: &mut Vec<u8>) -> Result<(), Bad> {
        if depth > MAX_DEPTH {
            return Err(Bad::Odd("values nested too deep"));
        }
        match self.peek()? {
            b'"' => self.string(out),
            b'{' => {
                let start = out.len();
                let mut members = Vec::new();
                self.members(depth, out, &mut members)?;
                if settle(out, &mut members) {
                    let mut again = vec![b'{'];
                    for (i, m) in members.iter().enumerate() {
                        if i > 0 {
                            again.push(b',');
                        }
                        again.extend_from_slice(&out[m.key.clone()]);
                        again.push(b':');
                        again.extend_from_slice(&out[m.value.clone()]);
                    }
                    again.push(b'}');
                    out.truncate(start);
                    out.extend_from_slice(&again);
                }
                Ok(())
            }
            b'[' => {
                self.at += 1;
                out.push(b'[');
                self.space();
                if self.peek()? == b']' {
                    self.at += 1;
                    out.push(b']');
                    return Ok(());
                }
                loop {
                    self.space();
                    self.value(depth + 1, out)?;
                    self.space();
                    let next = self.peek()?;
                    self.at += 1;
                    out.push(next);
                    match next {
                        b',' => {}
                        b']' => return Ok(()),
                        _ => return Err(Bad::Syntax),
                    }
                }
            }
            b't' => self.word(b"true", out),
            b'f' => self.word(b"false", out),
            b'n' => self.word(b"null", out),
            _ => self.number(out),
        }
    }

    fn word(&mut self, word: &[u8], out: &mut Vec<u8>) -> Result<(), Bad> {
        for (i, w) in word.iter().enumerate() {
            match self.b.get(self.at + i) {
                Some(b) if b == w => {}
                Some(_) => return Err(Bad::Syntax),
                None => return Err(self.short()),
            }
        }
        self.at += word.len();
        out.extend_from_slice(word);
        Ok(())
    }

    /// An object as written, `{"key":value,...}`; `members` in the order given.
    fn members(
        &mut self,
        depth: usize,
        out: &mut Vec<u8>,
        members: &mut Vec<Member>,
    ) -> Result<(), Bad> {
        self.at += 1;
        out.push(b'{');
        self.space();
        if self.peek()? == b'}' {
            self.at += 1;
            out.push(b'}');
            return Ok(());
        }
        loop {
            self.space();
            if self.peek()? != b'"' {
                return Err(Bad::Syntax);
            }
            let key = out.len();
            self.string(out)?;
            let key = key..out.len();
            self.space();
            if self.peek()? != b':' {
                return Err(Bad::Syntax);
            }
            self.at += 1;
            out.push(b':');
            self.space();
            let value = out.len();
            self.value(depth + 1, out)?;
            members.push(Member {
                key,
                value: value..out.len(),
            });
            self.space();
            let next = self.peek()?;
            self.at += 1;
            out.push(next);
            match next {
                b',' => {}
                b'}' => return Ok(()),
                _ => return Err(Bad::Syntax),
            }
        }
    }

    fn digits(&mut self) -> usize {
        let from = self.at;
        while self.b.get(self.at).is_some_and(u8::is_ascii_digit) {
            self.at += 1;
        }
        self.at - from
    }

    fn number(&mut self, out: &mut Vec<u8>) -> Result<(), Bad> {
        let start = self.at;
        if self.peek()? == b'-' {
            self.at += 1;
        }
        let first = self.at;
        let whole = self.digits();
        if whole == 0 {
            // A piece that ends after the sign reads on; anything else is not a number.
            self.peek()?;
            return Err(Bad::Syntax);
        }
        if whole > 1 && self.b[first] == b'0' {
            return Err(Bad::Syntax);
        }
        let mut plain = true;
        if self.b.get(self.at) == Some(&b'.') {
            plain = false;
            self.at += 1;
            if self.digits() == 0 {
                self.peek()?;
                return Err(Bad::Syntax);
            }
        }
        if let Some(b'e' | b'E') = self.b.get(self.at) {
            plain = false;
            self.at += 1;
            if let b'+' | b'-' = self.peek()? {
                self.at += 1;
            }
            if self.digits() == 0 {
                self.peek()?;
                return Err(Bad::Syntax);
            }
        }
        if self.at == self.b.len() && !self.last {
            return Err(Bad::End); // more digits may follow
        }
        let text = &self.b[start..self.at];
        // Whole numbers JavaScript holds exactly stay as they are; -0 becomes 0.
        if plain && whole <= 15 && text != b"-0" {
            out.extend_from_slice(text);
            return Ok(());
        }
        let n: f64 = std::str::from_utf8(text)
            .ok()
            .and_then(|t| t.parse().ok())
            .ok_or(Bad::Syntax)?;
        if !n.is_finite() {
            return Err(Bad::Odd("a number past what JavaScript holds"));
        }
        push_number(n, out);
        Ok(())
    }

    fn string(&mut self, out: &mut Vec<u8>) -> Result<(), Bad> {
        self.at += 1;
        out.push(b'"');
        loop {
            let from = self.at;
            while self
                .b
                .get(self.at)
                .is_some_and(|b| *b >= 0x20 && !matches!(b, b'"' | b'\\'))
            {
                self.at += 1;
            }
            push_lossy(&self.b[from..self.at], out);
            match self.peek()? {
                b'"' => {
                    self.at += 1;
                    out.push(b'"');
                    return Ok(());
                }
                b'\\' => self.escape(out)?,
                _ => return Err(Bad::Syntax), // a control character
            }
        }
    }

    fn escape(&mut self, out: &mut Vec<u8>) -> Result<(), Bad> {
        self.at += 1;
        let e = self.peek()?;
        self.at += 1;
        let c = match e {
            b'"' | b'\\' | b'/' => char::from(e),
            b'b' => '\u{8}',
            b'f' => '\u{c}',
            b'n' => '\n',
            b'r' => '\r',
            b't' => '\t',
            b'u' => {
                let code = self.hex4()?;
                match code {
                    0xd800..=0xdbff => match self.low_half()? {
                        Some(low) => {
                            let c = 0x10000 + ((code - 0xd800) << 10) + (low - 0xdc00);
                            char::from_u32(c).ok_or(Bad::Syntax)?
                        }
                        None => return half(code, out),
                    },
                    0xdc00..=0xdfff => return half(code, out),
                    _ => char::from_u32(code).ok_or(Bad::Syntax)?,
                }
            }
            _ => return Err(Bad::Syntax),
        };
        push_char(c, out);
        Ok(())
    }

    fn hex4(&mut self) -> Result<u32, Bad> {
        let mut code = 0;
        for _ in 0..4 {
            let digit = char::from(self.peek()?).to_digit(16).ok_or(Bad::Syntax)?;
            code = code << 4 | digit;
            self.at += 1;
        }
        Ok(code)
    }

    /// The second half of a surrogate pair, when an escape right here is one; else nothing is read.
    fn low_half(&mut self) -> Result<Option<u32>, Bad> {
        let from = self.at;
        if self.peek()? != b'\\' {
            return Ok(None);
        }
        self.at += 1;
        if self.peek()? == b'u' {
            self.at += 1;
            let code = self.hex4()?;
            if (0xdc00..=0xdfff).contains(&code) {
                return Ok(Some(code));
            }
        }
        self.at = from;
        Ok(None)
    }
}

/// Half a surrogate pair, as `JSON.stringify` writes it.
fn half(code: u32, out: &mut Vec<u8>) -> Result<(), Bad> {
    let _ = write!(out, "\\u{code:04x}"); // writing to a Vec does not fail
    Ok(())
}

/// A character inside a string, as `JSON.stringify` writes it.
fn push_char(c: char, out: &mut Vec<u8>) {
    match c {
        '"' => out.extend_from_slice(b"\\\""),
        '\\' => out.extend_from_slice(b"\\\\"),
        '\u{8}' => out.extend_from_slice(b"\\b"),
        '\u{c}' => out.extend_from_slice(b"\\f"),
        '\n' => out.extend_from_slice(b"\\n"),
        '\r' => out.extend_from_slice(b"\\r"),
        '\t' => out.extend_from_slice(b"\\t"),
        c if u32::from(c) < 0x20 => {
            let _ = write!(out, "\\u{:04x}", u32::from(c));
        }
        c => out.extend_from_slice(c.encode_utf8(&mut [0; 4]).as_bytes()),
    }
}

/// Bytes read as UTF-8 the way Node reads them: what is not UTF-8 becomes U+FFFD.
pub fn push_lossy(bytes: &[u8], out: &mut Vec<u8>) {
    for chunk in bytes.utf8_chunks() {
        out.extend_from_slice(chunk.valid().as_bytes());
        if !chunk.invalid().is_empty() {
            out.extend_from_slice("\u{fffd}".as_bytes());
        }
    }
}

/// Puts an object's members in JavaScript's order: a key given twice keeps its first place and its
/// last value; whole-number keys come first, ascending. Whether anything moved.
fn settle(text: &[u8], members: &mut Vec<Member>) -> bool {
    let key = |m: &Member| &text[m.key.clone()];
    let mut moved = false;
    if members.len() <= FEW_KEYS {
        let mut i = 1;
        while i < members.len() {
            match (0..i).find(|&k| key(&members[k]) == key(&members[i])) {
                Some(first) => {
                    members[first].value = members[i].value.clone();
                    members.remove(i);
                    moved = true;
                }
                None => i += 1,
            }
        }
    } else {
        let mut kept: Vec<Member> = Vec::with_capacity(members.len());
        let mut at: HashMap<&[u8], usize> = HashMap::with_capacity(members.len());
        for m in members.iter() {
            match at.get(key(m)) {
                Some(&first) => {
                    kept[first].value = m.value.clone();
                    moved = true;
                }
                None => {
                    at.insert(key(m), kept.len());
                    kept.push(m.clone());
                }
            }
        }
        if moved {
            *members = kept;
        }
    }
    if members.iter().any(|m| index_key(key(m)).is_some()) {
        // Stable: the other keys keep their order.
        members.sort_by_key(|m| index_key(key(m)).map_or((1, 0), |n| (0, n)));
        moved = true;
    }
    moved
}

/// The number of a key JavaScript treats as an array index ("0", "17"), given with its quotes.
fn index_key(quoted: &[u8]) -> Option<u64> {
    let digits = &quoted[1..quoted.len() - 1];
    if digits.is_empty()
        || digits.len() > 10
        || !digits.iter().all(u8::is_ascii_digit)
        || (digits.len() > 1 && digits[0] == b'0')
    {
        return None;
    }
    let n: u64 = std::str::from_utf8(digits).ok()?.parse().ok()?;
    (n < u64::from(u32::MAX)).then_some(n)
}

/// `String(value)` of a value written by `JSON.stringify`, appended to `out`. Ok(true): the text has
/// half a surrogate pair, given here as U+FFFD (as it is when stored).
pub fn push_js_text(value: &[u8], out: &mut Vec<u8>) -> Result<bool, String> {
    match value.first() {
        Some(b'"') => unescape(value, out),
        Some(b'[') => {
            let mut lone = false;
            let mut at = 1;
            while value.get(at).is_some_and(|b| *b != b']') {
                let end = skip(value, at);
                // Array.prototype.join: null is empty.
                if &value[at..end] != b"null" {
                    lone |= push_js_text(&value[at..end], out)?;
                }
                at = end;
                if value.get(at) == Some(&b',') {
                    out.push(b',');
                    at += 1;
                }
            }
            Ok(lone)
        }
        Some(b'{') => {
            // Its own `toString` would be asked, which is not a function: Node's build fails.
            let own = b"\"toString\"";
            if value.windows(own.len()).any(|w| w == own) {
                return Err("an object with its own toString where a text is needed".into());
            }
            out.extend_from_slice(b"[object Object]");
            Ok(false)
        }
        _ => {
            out.extend_from_slice(value);
            Ok(false)
        }
    }
}

/// Where the value starting at `at` ends, in text written by `JSON.stringify`.
fn skip(text: &[u8], mut at: usize) -> usize {
    let mut depth = 0usize;
    let mut quoted = false;
    while let Some(&b) = text.get(at) {
        if quoted {
            match b {
                b'\\' => at += 1,
                b'"' => quoted = false,
                _ => {}
            }
        } else {
            match b {
                b'"' => quoted = true,
                b'[' | b'{' => depth += 1,
                b',' if depth == 0 => return at,
                b']' | b'}' if depth == 0 => return at,
                b']' | b'}' => depth -= 1,
                _ => {}
            }
        }
        at += 1;
    }
    text.len()
}

/// The text of a string written by `JSON.stringify`.
fn unescape(quoted: &[u8], out: &mut Vec<u8>) -> Result<bool, String> {
    let bad = || "a string that does not read back".to_string();
    let inner = quoted
        .strip_prefix(b"\"")
        .and_then(|q| q.strip_suffix(b"\""))
        .ok_or_else(bad)?;
    let mut lone = false;
    let mut rest = inner;
    while let Some(slash) = rest.iter().position(|b| *b == b'\\') {
        out.extend_from_slice(&rest[..slash]);
        let e = *rest.get(slash + 1).ok_or_else(bad)?;
        let mut used = slash + 2;
        match e {
            b'b' => out.push(8),
            b'f' => out.push(0xc),
            b'n' => out.push(b'\n'),
            b'r' => out.push(b'\r'),
            b't' => out.push(b'\t'),
            b'u' => {
                let code = rest
                    .get(used..used + 4)
                    .and_then(|h| std::str::from_utf8(h).ok())
                    .and_then(|h| u32::from_str_radix(h, 16).ok())
                    .ok_or_else(bad)?;
                used += 4;
                let c = char::from_u32(code).unwrap_or_else(|| {
                    lone = true;
                    '\u{fffd}'
                });
                out.extend_from_slice(c.encode_utf8(&mut [0; 4]).as_bytes());
            }
            other => out.push(other),
        }
        rest = &rest[used..];
    }
    out.extend_from_slice(rest);
    Ok(lone)
}

/// `String(n)`: the fewest digits that give the number back, with an exponent where JavaScript
/// writes one.
pub fn push_number(n: f64, out: &mut Vec<u8>) {
    // Writing to a Vec does not fail.
    let _ = if n.is_nan() {
        write!(out, "NaN")
    } else if n.is_infinite() {
        write!(out, "{}Infinity", if n < 0.0 { "-" } else { "" })
    } else if n == 0.0 {
        write!(out, "0")
    } else if (1e-6..1e21).contains(&n.abs()) {
        write!(out, "{n}")
    } else {
        let text = format!("{n:e}");
        match text.split_once('e') {
            Some((digits, power)) if !power.starts_with('-') => write!(out, "{digits}e+{power}"),
            _ => write!(out, "{text}"),
        }
    };
}

/// `Number(text)`.
pub fn number_of(text: &str) -> Result<f64, String> {
    let t = crate::settings::js_trim(text);
    if t.is_empty() {
        return Ok(0.0);
    }
    if let Some("0x" | "0X" | "0o" | "0O" | "0b" | "0B") = t.get(..2) {
        return Err("a number written in another base".into());
    }
    let (sign, body) = match t.as_bytes()[0] {
        b'-' => (-1.0, &t[1..]),
        b'+' => (1.0, &t[1..]),
        _ => (1.0, t),
    };
    if body == "Infinity" {
        return Ok(sign * f64::INFINITY);
    }
    // Digits, a point, an exponent: what is left of Rust's reading (inf, nan) is not JavaScript's.
    let plain = body
        .bytes()
        .all(|b| b.is_ascii_digit() || matches!(b, b'.' | b'e' | b'E' | b'+' | b'-'))
        && !body.starts_with(['+', '-']);
    Ok(match body.parse::<f64>() {
        Ok(n) if plain => sign * n,
        _ => f64::NAN,
    })
}

/// JavaScript's ToInt32: what an Int32Array keeps of a number.
pub fn to_int32(n: f64) -> i32 {
    if !n.is_finite() {
        return 0;
    }
    let low = n.trunc().rem_euclid(4_294_967_296.0);
    low as u32 as i32
}

/// builder.ts's date: `Date.parse` of the text, with its space made a `T` and a missing zone made
/// UTC. Only the forms this server and SQLite write; another is an error (V8 also reads free text,
/// some of it in the server's own time zone).
pub fn date_ms(text: &str) -> Result<f64, String> {
    if matches!(text, "" | "Invalid date") {
        return Ok(f64::NAN);
    }
    read_date(text).ok_or_else(|| "a date only Node reads".to_string())
}

fn read_date(text: &str) -> Option<f64> {
    let b = text.as_bytes();
    let two = |at: usize| -> Option<i64> {
        let (x, y) = (*b.get(at)?, *b.get(at + 1)?);
        (x.is_ascii_digit() && y.is_ascii_digit())
            .then(|| i64::from(x - b'0') * 10 + i64::from(y - b'0'))
    };
    let is = |at: usize, c: u8| b.get(at) == Some(&c);
    let (year, month, day) = (two(0)? * 100 + two(2)?, two(5)?, two(8)?);
    if !is(4, b'-') || !is(7, b'-') || !(1..=12).contains(&month) || !(1..=31).contains(&day) {
        return None;
    }
    // Howard Hinnant's days-from-civil; a day past the month's end runs on, as in V8.
    let (y, m) = if month <= 2 {
        (year - 1, month + 9)
    } else {
        (year, month - 3)
    };
    let era = y.div_euclid(400);
    let yoe = y - era * 400;
    let doe = yoe * 365 + yoe / 4 - yoe / 100 + (153 * m + 2) / 5 + day - 1;
    let days = era * 146_097 + doe - 719_468;
    if b.len() == 10 {
        return Some((days * 86_400_000) as f64);
    }
    let spaced = match b[10] {
        b' ' => true,
        b'T' => false,
        _ => return None,
    };
    let (hour, minute) = (two(11)?, two(14)?);
    if !is(13, b':') || hour > 23 || minute > 59 {
        return None;
    }
    let (mut at, mut second, mut ms) = (16, 0, 0);
    if is(at, b':') {
        second = two(17)?;
        at = 19;
        if second > 59 {
            return None;
        }
        if is(at, b'.') {
            at += 1;
            let digits = b[at..].iter().take_while(|c| c.is_ascii_digit()).count();
            if digits == 0 {
                return None;
            }
            // Past the third digit they are dropped.
            for i in 0..3 {
                ms = ms * 10
                    + if i < digits {
                        i64::from(b[at + i] - b'0')
                    } else {
                        0
                    };
            }
            at += digits;
        }
    }
    // The zone: after a space when the time was, right after the time when it follows a T.
    let mut zone = 0;
    if at == b.len() {
        if !spaced {
            return None; // the server's own time zone
        }
    } else {
        if spaced {
            if !is(at, b' ') {
                return None;
            }
            at += 1;
        }
        let sign = match b.get(at)? {
            b'Z' if at + 1 == b.len() => 0,
            b'+' => 1,
            b'-' => -1,
            _ => return None,
        };
        if sign != 0 {
            let minutes = if is(at + 3, b':') { at + 4 } else { at + 3 };
            let (h, m) = (two(at + 1)?, two(minutes)?);
            if h > 23 || m > 59 || minutes + 2 != b.len() {
                return None;
            }
            zone = sign * (h * 60 + m);
        }
    }
    let seconds = days * 86_400 + hour * 3600 + (minute - zone) * 60 + second;
    Some((seconds * 1000 + ms) as f64)
}

/// JavaScript's order of two texts (UTF-16 units), given as UTF-8: byte order, but for characters
/// past U+FFFF, which come before U+E000..U+FFFF.
pub fn js_order(a: &[u8], b: &[u8]) -> Ordering {
    let rank = |b: u8| match b {
        0xee | 0xef => b + 7,
        0xf0.. => b - 2,
        _ => b,
    };
    match a.iter().zip(b).find(|(x, y)| x != y) {
        Some((&x, &y)) => rank(x).cmp(&rank(y)),
        None => a.len().cmp(&b.len()),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::io::Write as _;

    fn whole(text: &[u8]) -> Option<Vec<String>> {
        let mut out = Vec::new();
        let ok = each_item(Stored::Text(text), &mut |item| {
            out.push(if item.object {
                let mut shape = Vec::new();
                item.shape(&mut shape);
                let values: Vec<String> = item
                    .values()
                    .map(|v| String::from_utf8(v.to_vec()).unwrap())
                    .collect();
                format!("{} {}", String::from_utf8(shape).unwrap(), values.join(" "))
            } else {
                String::from_utf8(item.whole().to_vec()).unwrap()
            });
            Ok(())
        })
        .unwrap();
        ok.then_some(out)
    }

    #[test]
    fn entries_read_as_javascript_reads_them() {
        let got = whole(
            br#" [ {"b":1.50,"10":2,"2":[ 1e3 , -0 ],"b":"x\/\u00e9\u0001\ud83d\ude00\ud83d"} , null, 1e21, 12345678901234567890, {"n":{"z":1,"1":2,"z":3}}, {} ] "#,
        )
        .unwrap();
        assert_eq!(
            got,
            [
                "[\"2\",\"10\",\"b\"] [1000,0] 2 \"x/\u{e9}\\u0001\u{1f600}\\ud83d\"",
                "null",
                "1e+21",
                "12345678901234567000",
                "[\"n\"] {\"1\":2,\"z\":3}",
                "[] ",
            ]
        );
        assert_eq!(whole(b"[]").unwrap().len(), 0);
        for not in [
            "",
            "{}",
            "null",
            "[1,]",
            "[1",
            "[01]",
            "[1.]",
            "[.5]",
            "[+1]",
            "[1e]",
            "[\"\n\"]",
            "[\"\\x\"]",
            "[tru]",
            "[1] x",
            "\u{feff}[1]",
            "[{\"a\"}]",
            "[{a:1}]",
            "[-]",
            "[\"a]",
        ] {
            assert!(whole(not.as_bytes()).is_none(), "{not:?}");
        }
        assert!(each_item(Stored::Text(b"[1e999]"), &mut |_| Ok(())).is_err());
    }

    /// Entries that cross the pieces a packed list comes in, and one longer than a piece.
    #[test]
    fn packed_lists_read_the_same() {
        let long = "y".repeat(3 * PIECE);
        let mut text = String::from("[");
        for i in 0..9000 {
            text.push_str(&format!(
                "{{\"id\":{i},\"n\":\"Film \\u00e9 {i}\"}} , {i}.25,"
            ));
        }
        text.push_str(&format!("\"{long}\"]"));
        let pack = |text: &str| {
            let mut z = flate2::write::ZlibEncoder::new(Vec::new(), flate2::Compression::fast());
            z.write_all(text.as_bytes()).unwrap();
            z.finish().unwrap()
        };
        let packed = pack(&text);
        let mut items = Vec::new();
        let ok = each_item(Stored::Deflated(&packed), &mut |i| {
            items.push(i.text.clone());
            Ok(())
        });
        assert_eq!(ok, Ok(true));
        assert_eq!(items.len(), 18_001);
        assert_eq!(
            items[17_998],
            "{\"id\":8999,\"n\":\"Film \u{e9} 8999\"}".as_bytes()
        );
        assert_eq!(items[17_999], b"8999.25");
        assert_eq!(items[18_000].len(), long.len() + 2);
        let nothing = &mut |_: &Item| Ok(());
        assert_eq!(each_item(Stored::Deflated(&pack("[1")), nothing), Ok(false));
        assert!(each_item(Stored::Deflated(&packed[..packed.len() / 2]), nothing).is_err());
        assert!(each_item(Stored::Deflated(b""), nothing).is_err());
    }

    #[test]
    fn texts_numbers_and_dates() {
        let text = |v: &str| {
            let mut out = Vec::new();
            let lone = push_js_text(v.as_bytes(), &mut out).unwrap();
            (String::from_utf8(out).unwrap(), lone)
        };
        assert_eq!(text("\"a\\n\\\"\\u0001\"").0, "a\n\"\u{1}");
        assert_eq!(text("\"\\ud800\""), ("\u{fffd}".into(), true));
        assert_eq!(
            text("[1,null,[\"a,\",{\"b\":[]}],\"]\"]").0,
            "1,,a,,[object Object],]"
        );
        assert_eq!(text("[]").0, "");
        assert!(push_js_text(b"{\"toString\":1}", &mut Vec::new()).is_err());

        let number = |n: f64| {
            let mut out = Vec::new();
            push_number(n, &mut out);
            String::from_utf8(out).unwrap()
        };
        assert_eq!(number(1e21), "1e+21");
        assert_eq!(number(1.5e-7), "1.5e-7");
        assert_eq!(number(0.000001), "0.000001");
        assert_eq!(number(123456789012345680000.0), "123456789012345680000");
        for (t, want) in [
            ("", 0.0),
            (" 7.5\n", 7.5),
            (".5", 0.5),
            ("5.", 5.0),
            ("-1e3", -1000.0),
        ] {
            assert_eq!(number_of(t), Ok(want), "{t}");
        }
        for t in [
            "x", "1 2", "inf", "nan", "--1", "1e", "infinity", "+-1", ".",
        ] {
            assert!(number_of(t).unwrap().is_nan(), "{t}");
        }
        assert_eq!(to_int32(4_294_967_297.0), 1);
        assert_eq!(to_int32(3_000_000_000.0), -1_294_967_296);
        assert_eq!(to_int32(-1.9), -1);

        // Recorded from Node (builder.ts's conversion).
        for (t, want) in [
            ("2026-10-20 12:34:56.789 +00:00", 1_792_499_696_789.0),
            ("2026-10-20 12:34:56.789 -0530", 1_792_519_496_789.0),
            ("2026-10-20 12:34", 1_792_499_640_000.0),
            ("2026-10-20 12:34:56.7", 1_792_499_696_700.0),
            ("2026-10-20 12:34:56.123456789 +00:00", 1_792_499_696_123.0),
            ("2026-10-20T12:34:56.789+02:00", 1_792_492_496_789.0),
            ("2026-10-20", 1_792_454_400_000.0),
            ("2026-02-30 00:00:00.000 +00:00", 1_772_409_600_000.0),
            ("1969-12-31 23:59:59.999 +00:00", -1.0),
            ("0001-01-01 00:00:00", -62_135_596_800_000.0),
            ("2026-10-20 12:34:56.789 Z", 1_792_499_696_789.0),
        ] {
            assert_eq!(date_ms(t), Ok(want), "{t}");
        }
        for t in [
            "2026-10-20T12:34:56",
            "2026-10-20 12:34:56Z",
            "0",
            "2026-13-01",
            "Tue Oct 20 2026",
        ] {
            assert!(date_ms(t).is_err(), "{t}");
        }
    }

    #[test]
    fn texts_order_as_in_javascript() {
        let words = [
            "",
            "a",
            "ab",
            "b",
            "é",
            "日",
            "\u{1f600}",
            "\u{1f601}",
            "\u{e000}",
            "\u{ffee}",
        ];
        for (i, a) in words.iter().enumerate() {
            for (k, b) in words.iter().enumerate() {
                assert_eq!(js_order(a.as_bytes(), b.as_bytes()), i.cmp(&k), "{a} {b}");
                assert_eq!(a.encode_utf16().cmp(b.encode_utf16()), i.cmp(&k));
            }
        }
    }
}
