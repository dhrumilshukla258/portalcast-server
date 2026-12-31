//! GET /api/user/progress (routes/account/user.ts): the viewer's watch progress, the rows
//! Continue Watching draws, from the database: the viewer store's rows in media id order
//! (content/viewers.ts progressRows), `meta` parsed, `screenshot_uri` re-proxied,
//! "mirror" rows for the other versions of a title (content/progressMirror.ts) and the title's
//! wide art as `backdrop_path`. rust/tests/cases/progress.json is recorded from Node.
//!
//! Left to Node (None): a stored value of an unexpected type or date form, a meta nested over 64
//! deep, one that is neither an object nor a plain value where the code would spread or compare it,
//! and a request with a query.

use crate::catalog_page::{ImageCtx, proxied_image_url};
use crate::outcome::{Outcome, reply};
use hyper::StatusCode;
use portalcast_base::catalog_build_json::push_number;
use portalcast_base::js_number::number_of;
use rusqlite::Connection;
use rusqlite::types::ValueRef;
use std::collections::{HashMap, HashSet};

const PATH: &str = "/api/user/progress";
/// Bound values in one query (SQLite's limit is higher; a viewer never gets near).
const MAX_BOUND: usize = 20_000;

/// The request: GET /api/user/progress, which takes no query.
#[derive(Debug, PartialEq)]
pub struct Asked;

impl Asked {
    pub fn read(path: &str, query: Option<&str>) -> Option<Asked> {
        (path == PATH && query.is_none_or(str::is_empty)).then_some(Asked)
    }
}

// ── JSON as JavaScript holds it: objects keep JavaScript's key order ────────────

#[derive(Clone, Debug, PartialEq)]
enum J {
    Null,
    Bool(bool),
    Num(f64),
    Str(String),
    Arr(Vec<J>),
    Obj(Fields),
}

type Fields = Vec<(String, J)>;

enum Bad {
    /// JSON.parse would throw.
    Invalid,
    /// JavaScript would read it, this cannot write it back the same.
    Unsupported,
}

/// Half a surrogate pair, which a text cut in the middle of a letter ends with and a `String` cannot hold: this
/// character and its four digits stand for it (`quoted`).
const HALF: char = '\u{fdd0}';

/// An array index: "0", or digits without a leading zero up to 2^32 - 2.
fn array_index(key: &str) -> Option<u32> {
    let ok = key == "0" || (!key.starts_with('0') && !key.is_empty());
    if !ok || key.len() > 10 || !key.bytes().all(|b| b.is_ascii_digit()) {
        return None;
    }
    key.parse::<u64>()
        .ok()
        .filter(|n| *n < u64::from(u32::MAX))
        .map(|n| n as u32)
}

/// An object's keys as JavaScript lists them: indexes ascending, then the rest as written.
fn js_order(fields: Fields) -> Fields {
    let (mut indexes, rest): (Vec<_>, Vec<_>) = fields
        .into_iter()
        .partition(|(k, _)| array_index(k).is_some());
    indexes.sort_by_key(|(k, _)| array_index(k));
    indexes.extend(rest);
    indexes
}

struct Parser<'a> {
    b: &'a [u8],
    at: usize,
}

impl Parser<'_> {
    fn space(&mut self) {
        while matches!(self.b.get(self.at), Some(b' ' | b'\t' | b'\n' | b'\r')) {
            self.at += 1;
        }
    }

    fn eat(&mut self, word: &str) -> bool {
        if self.b[self.at..].starts_with(word.as_bytes()) {
            self.at += word.len();
            true
        } else {
            false
        }
    }

    fn value(&mut self, depth: usize) -> Result<J, Bad> {
        if depth > 64 {
            return Err(Bad::Unsupported);
        }
        self.space();
        match self.b.get(self.at).ok_or(Bad::Invalid)? {
            b'n' if self.eat("null") => Ok(J::Null),
            b't' if self.eat("true") => Ok(J::Bool(true)),
            b'f' if self.eat("false") => Ok(J::Bool(false)),
            b'"' => Ok(J::Str(self.string()?)),
            b'[' => {
                self.at += 1;
                let mut items = Vec::new();
                self.space();
                if self.b.get(self.at) == Some(&b']') {
                    self.at += 1;
                    return Ok(J::Arr(items));
                }
                loop {
                    items.push(self.value(depth + 1)?);
                    self.space();
                    match self.b.get(self.at) {
                        Some(b',') => self.at += 1,
                        Some(b']') => {
                            self.at += 1;
                            return Ok(J::Arr(items));
                        }
                        _ => return Err(Bad::Invalid),
                    }
                }
            }
            b'{' => {
                self.at += 1;
                let mut fields: Fields = Vec::new();
                self.space();
                if self.b.get(self.at) == Some(&b'}') {
                    self.at += 1;
                    return Ok(J::Obj(fields));
                }
                loop {
                    self.space();
                    if self.b.get(self.at) != Some(&b'"') {
                        return Err(Bad::Invalid);
                    }
                    let key = self.string()?;
                    self.space();
                    if self.b.get(self.at) != Some(&b':') {
                        return Err(Bad::Invalid);
                    }
                    self.at += 1;
                    let value = self.value(depth + 1)?;
                    // A key given twice keeps its first place and takes the last value.
                    match fields.iter_mut().find(|(k, _)| *k == key) {
                        Some(slot) => slot.1 = value,
                        None => fields.push((key, value)),
                    }
                    self.space();
                    match self.b.get(self.at) {
                        Some(b',') => self.at += 1,
                        Some(b'}') => {
                            self.at += 1;
                            return Ok(J::Obj(js_order(fields)));
                        }
                        _ => return Err(Bad::Invalid),
                    }
                }
            }
            b'-' | b'0'..=b'9' => self.number(),
            _ => Err(Bad::Invalid),
        }
    }

    fn digits(&mut self) -> usize {
        let from = self.at;
        while self.b.get(self.at).is_some_and(u8::is_ascii_digit) {
            self.at += 1;
        }
        self.at - from
    }

    fn number(&mut self) -> Result<J, Bad> {
        let from = self.at;
        if self.b.get(self.at) == Some(&b'-') {
            self.at += 1;
        }
        match self.b.get(self.at) {
            Some(b'0') => self.at += 1,
            Some(b'1'..=b'9') => {
                self.digits();
            }
            _ => return Err(Bad::Invalid),
        }
        if self.b.get(self.at) == Some(&b'.') {
            self.at += 1;
            if self.digits() == 0 {
                return Err(Bad::Invalid);
            }
        }
        if matches!(self.b.get(self.at), Some(b'e' | b'E')) {
            self.at += 1;
            if matches!(self.b.get(self.at), Some(b'+' | b'-')) {
                self.at += 1;
            }
            if self.digits() == 0 {
                return Err(Bad::Invalid);
            }
        }
        let text = std::str::from_utf8(&self.b[from..self.at]).map_err(|_| Bad::Invalid)?;
        text.parse().map(J::Num).map_err(|_| Bad::Invalid)
    }

    fn hex4(&mut self) -> Result<u32, Bad> {
        let part = self.b.get(self.at..self.at + 4).ok_or(Bad::Invalid)?;
        let text = std::str::from_utf8(part).map_err(|_| Bad::Invalid)?;
        if !text.bytes().all(|b| b.is_ascii_hexdigit()) {
            return Err(Bad::Invalid);
        }
        self.at += 4;
        u32::from_str_radix(text, 16).map_err(|_| Bad::Invalid)
    }

    /// The letter whose first half was read, when its second follows.
    fn second_half(&mut self, first: u32) -> Option<char> {
        let from = self.at;
        if (0xD800..0xDC00).contains(&first)
            && self.eat("\\u")
            && let Ok(second @ 0xDC00..0xE000) = self.hex4()
        {
            return char::from_u32(0x10000 + ((first - 0xD800) << 10) + (second - 0xDC00));
        }
        self.at = from;
        None
    }

    fn string(&mut self) -> Result<String, Bad> {
        self.at += 1;
        let mut out: Vec<u8> = Vec::new();
        loop {
            let c = *self.b.get(self.at).ok_or(Bad::Invalid)?;
            self.at += 1;
            match c {
                b'"' => return String::from_utf8(out).map_err(|_| Bad::Invalid),
                0..=0x1f => return Err(Bad::Invalid),
                b'\\' => {
                    let e = *self.b.get(self.at).ok_or(Bad::Invalid)?;
                    self.at += 1;
                    let ch = match e {
                        b'"' => '"',
                        b'\\' => '\\',
                        b'/' => '/',
                        b'b' => '\u{8}',
                        b'f' => '\u{c}',
                        b'n' => '\n',
                        b'r' => '\r',
                        b't' => '\t',
                        b'u' => {
                            let first = self.hex4()?;
                            match char::from_u32(first).or_else(|| self.second_half(first)) {
                                Some(ch) => ch,
                                None => {
                                    out.extend_from_slice(format!("{HALF}{first:04x}").as_bytes());
                                    continue;
                                }
                            }
                        }
                        _ => return Err(Bad::Invalid),
                    };
                    let mut buf = [0u8; 4];
                    out.extend_from_slice(ch.encode_utf8(&mut buf).as_bytes());
                }
                _ => out.push(c),
            }
        }
    }
}

/// JSON.parse of stored text.
fn parse(text: &str) -> Result<J, Bad> {
    let mut p = Parser {
        b: text.as_bytes(),
        at: 0,
    };
    let v = p.value(0)?;
    p.space();
    if p.at == p.b.len() {
        Ok(v)
    } else {
        Err(Bad::Invalid)
    }
}

/// `String(number)`.
fn js_num(f: f64) -> String {
    let mut out = Vec::new();
    push_number(f, &mut out);
    String::from_utf8_lossy(&out).into_owned()
}

/// JSON.stringify of a text.
fn quoted(text: &str) -> Option<String> {
    let json = serde_json::to_string(text).ok()?;
    let mut parts = json.split(HALF);
    let mut out = parts.next()?.to_string();
    for part in parts {
        let code = part.get(..4).and_then(|c| u32::from_str_radix(c, 16).ok());
        if code.is_some_and(|code| (0xD800..0xE000).contains(&code)) {
            out.push_str("\\u");
        } else {
            out.push(HALF);
        }
        out.push_str(part);
    }
    Some(out)
}

/// JSON.stringify of a value.
fn write(j: &J, out: &mut String) -> Option<()> {
    match j {
        J::Null => out.push_str("null"),
        J::Bool(b) => out.push_str(if *b { "true" } else { "false" }),
        // One too large for a number is infinite, which JSON has no word for.
        J::Num(n) if !n.is_finite() => out.push_str("null"),
        J::Num(n) => out.push_str(&js_num(*n)),
        J::Str(s) => out.push_str(&quoted(s)?),
        J::Arr(items) => {
            out.push('[');
            for (i, item) in items.iter().enumerate() {
                if i > 0 {
                    out.push(',');
                }
                write(item, out)?;
            }
            out.push(']');
        }
        J::Obj(fields) => {
            out.push('{');
            for (i, (k, v)) in fields.iter().enumerate() {
                if i > 0 {
                    out.push(',');
                }
                out.push_str(&quoted(k)?);
                out.push(':');
                write(v, out)?;
            }
            out.push('}');
        }
    }
    Some(())
}

fn field<'a>(fields: &'a Fields, key: &str) -> Option<&'a J> {
    fields.iter().find(|(k, _)| k == key).map(|(_, v)| v)
}

fn set(fields: &mut Fields, key: &str, value: J) {
    match fields.iter_mut().find(|(k, _)| k == key) {
        Some(slot) => slot.1 = value,
        None => fields.push((key.to_string(), value)),
    }
}

/// A property of a value, when it is an object (JavaScript's `undefined` otherwise).
fn prop<'a>(j: &'a J, key: &str) -> Option<&'a J> {
    match j {
        J::Obj(f) => field(f, key),
        _ => None,
    }
}

fn truthy(j: Option<&J>) -> bool {
    match j {
        None | Some(J::Null) | Some(J::Bool(false)) => false,
        Some(J::Num(n)) => *n != 0.0,
        Some(J::Str(s)) => !s.is_empty(),
        Some(_) => true,
    }
}

/// `Number(x) || 0` for what a stored timestamp may be. None: not a plain value, or a text like "1e3".
fn number_or_zero(j: Option<&J>) -> Option<f64> {
    Some(match j {
        None | Some(J::Null) | Some(J::Bool(false)) => 0.0,
        Some(J::Bool(true)) => 1.0,
        Some(J::Num(n)) => *n,
        // A date written out, words: no number.
        Some(J::Str(s)) => {
            let n = number_of(Some(&serde_json::to_string(s).ok()?))?;
            if n.is_nan() { 0.0 } else { n }
        }
        _ => return None,
    })
}

/// `x == 1`. None: an array (compared as its text).
fn loosely_one(j: Option<&J>) -> Option<bool> {
    Some(match j {
        None | Some(J::Null) | Some(J::Obj(_)) => false,
        Some(J::Bool(b)) => *b,
        Some(J::Num(n)) => *n == 1.0,
        Some(J::Str(s)) if !s.contains('1') => false,
        Some(J::Str(s)) if s == "1" => true,
        _ => return None,
    })
}

/// `String(x)` of a plain value.
fn text_of(j: &J) -> Option<String> {
    match j {
        J::Str(s) => Some(s.clone()),
        J::Num(n) => Some(js_num(*n)),
        J::Bool(b) => Some(b.to_string()),
        _ => None,
    }
}

// ── the rows ────────────────────────────────────────────────────────────────

fn iso(ms: i64) -> String {
    let days = ms.div_euclid(86_400_000);
    let rest = ms.rem_euclid(86_400_000);
    let z = days + 719_468;
    let era = z.div_euclid(146_097);
    let doe = z - era * 146_097;
    let yoe = (doe - doe / 1460 + doe / 36_524 - doe / 146_096) / 365;
    let doy = doe - (365 * yoe + yoe / 4 - yoe / 100);
    let mp = (5 * doy + 2) / 153;
    let day = doy - (153 * mp + 2) / 5 + 1;
    let month = if mp < 10 { mp + 3 } else { mp - 9 };
    let year = yoe + era * 400 + i64::from(month <= 2);
    format!(
        "{year:04}-{month:02}-{day:02}T{:02}:{:02}:{:02}.{:03}Z",
        rest / 3_600_000,
        rest / 60_000 % 60,
        rest / 1000 % 60,
        rest % 1000
    )
}

fn text_column(v: ValueRef) -> Option<Option<String>> {
    match v {
        ValueRef::Null => Some(None),
        ValueRef::Text(t) => Some(Some(std::str::from_utf8(t).ok()?.to_string())),
        _ => None,
    }
}

/// The viewer's rows as the store hands them to the route (media id order), `meta` parsed
/// once as the route does (text that is not JSON stays text).
fn rows_of(conn: &Connection, user: i64, profile: i64) -> Option<Vec<Fields>> {
    let mut stmt = conn
        .prepare(
            "SELECT userId, profileId, mediaId, progress, completed, meta, createdAt, updatedAt \
             FROM user_progress WHERE userId = ?1 AND profileId = ?2 ORDER BY mediaId",
        )
        .ok()?;
    let mut rows = stmt.query([user, profile]).ok()?;
    let mut out = Vec::new();
    while let Some(row) = rows.next().ok()? {
        let int = |i: usize| match row.get_ref(i).ok()? {
            ValueRef::Integer(n) => Some(J::Num(n as f64)),
            _ => None,
        };
        let progress = match row.get_ref(3).ok()? {
            ValueRef::Null => J::Null,
            ValueRef::Real(f) => J::Num(f),
            ValueRef::Integer(n) => J::Num(n as f64),
            _ => return None,
        };
        let completed = match row.get_ref(4).ok()? {
            ValueRef::Null => J::Null,
            ValueRef::Integer(0) => J::Bool(false),
            ValueRef::Integer(1) => J::Bool(true),
            _ => return None,
        };
        let meta = match text_column(row.get_ref(5).ok()?)? {
            None => J::Null,
            Some(t) => match parse(&t) {
                Ok(v) => v,
                Err(Bad::Invalid) => J::Str(t),
                Err(Bad::Unsupported) => return None,
            },
        };
        let date = |i: usize| match row.get_ref(i).ok()? {
            ValueRef::Text(t) => Some(J::Str(iso(crate::viewer::sequelize_ms(
                std::str::from_utf8(t).ok()?,
            )?))),
            _ => None,
        };
        let media = match row.get_ref(2).ok()? {
            ValueRef::Text(t) => J::Str(std::str::from_utf8(t).ok()?.to_string()),
            _ => return None,
        };
        out.push(vec![
            ("userId".to_string(), int(0)?),
            ("profileId".to_string(), int(1)?),
            ("mediaId".to_string(), media),
            ("progress".to_string(), progress),
            ("completed".to_string(), completed),
            ("meta".to_string(), meta),
            ("createdAt".to_string(), date(6)?),
            ("updatedAt".to_string(), date(7)?),
        ]);
    }
    Some(out)
}

fn media_id(row: &Fields) -> &str {
    match field(row, "mediaId") {
        Some(J::Str(s)) => s,
        _ => "",
    }
}

fn meta_of(row: &Fields) -> &J {
    field(row, "meta").unwrap_or(&J::Null)
}

fn marks(n: usize) -> String {
    vec!["?"; n].join(", ")
}

/// progressMirror.ts contentIdOf. Outer None: left to Node.
fn content_id_of(row: &Fields) -> Option<Option<String>> {
    let meta = meta_of(row);
    let kind = if prop(meta, "type") == Some(&J::Str("series".into()))
        || loosely_one(prop(meta, "is_series"))?
    {
        "series"
    } else if prop(meta, "type") == Some(&J::Str("movie".into())) || !truthy(prop(meta, "type")) {
        "movie"
    } else {
        return Some(None);
    };
    let id = media_id(row);
    if kind == "series" {
        let own = match prop(meta, "mediaId") {
            None | Some(J::Null) => id.to_string(),
            Some(j) => text_of(j)?,
        };
        if own != id {
            return Some(None);
        }
    }
    if let Some(J::Str(c)) = prop(meta, "catalogId")
        && c.starts_with(&format!("{kind}_"))
    {
        return Some(Some(c.clone()));
    }
    Some(Some(format!("{kind}_{id}")))
}

fn stamp(row: &Fields) -> Option<f64> {
    number_or_zero(prop(meta_of(row), "timestamp"))
}

/// `SELECT id, groupKey FROM content_meta WHERE <column> IN (...)` as Sequelize sends it.
fn id_and_group(
    conn: &Connection,
    column: &str,
    values: &[&str],
) -> Option<Vec<(String, Option<String>)>> {
    if values.len() > MAX_BOUND {
        return None;
    }
    let sql = format!(
        "SELECT `id`, `groupKey` FROM `content_meta` AS `ContentMeta` WHERE `ContentMeta`.`{column}` IN ({})",
        marks(values.len())
    );
    let mut stmt = conn.prepare(&sql).ok()?;
    let mut rows = stmt.query(rusqlite::params_from_iter(values)).ok()?;
    let mut out = Vec::new();
    while let Some(row) = rows.next().ok()? {
        let id = text_column(row.get_ref(0).ok()?)??;
        out.push((id, text_column(row.get_ref(1).ok()?)?));
    }
    Some(out)
}

/// `/^movie_L(\d+)$/` of a content id: the number.
fn local_movie(id: &str) -> Option<u64> {
    let rest = id.strip_prefix("movie_L")?;
    if rest.is_empty() || rest.len() > 15 || !rest.bytes().all(|b| b.is_ascii_digit()) {
        return None;
    }
    rest.parse().ok()
}

/// progressMirror.ts withProgressMirrors.
fn with_mirrors(conn: &Connection, rows: Vec<Fields>) -> Option<Vec<Fields>> {
    let mut order: Vec<String> = Vec::new();
    let mut by_content: HashMap<String, Vec<usize>> = HashMap::new();
    for (i, row) in rows.iter().enumerate() {
        if prop(meta_of(row), "type") == Some(&J::Str("tv".into())) {
            continue;
        }
        let Some(cid) = content_id_of(row)? else {
            continue;
        };
        if !by_content.contains_key(&cid) {
            order.push(cid.clone());
        }
        by_content.entry(cid).or_default().push(i);
    }
    if by_content.is_empty() {
        return Some(rows);
    }
    let keys: Vec<&str> = order.iter().map(String::as_str).collect();
    let own = id_and_group(conn, "id", &keys)?;
    let mut groups: Vec<&str> = Vec::new();
    for g in own.iter().filter_map(|(_, g)| g.as_deref()) {
        if !g.is_empty() && !groups.contains(&g) {
            groups.push(g);
        }
    }
    if groups.is_empty() {
        return Some(rows);
    }
    let members = id_and_group(conn, "groupKey", &groups)?;
    let mut by_group: HashMap<&str, Vec<&str>> = HashMap::new();
    for (id, g) in &members {
        if let Some(g) = g {
            by_group.entry(g).or_default().push(id);
        }
    }
    // Local movies also resume by their file ids.
    let local: Vec<u64> = members
        .iter()
        .filter_map(|(id, _)| local_movie(id))
        .collect();
    let mut files: HashMap<u64, Vec<String>> = HashMap::new();
    if !local.is_empty() {
        let sql = format!(
            "SELECT `id` FROM `local_items` AS `LocalItem` WHERE `LocalItem`.`id` IN ({})",
            marks(local.len())
        );
        let mut stmt = conn.prepare(&sql).ok()?;
        let params = local.iter().map(|n| *n as i64);
        let mut present = Vec::new();
        let mut q = stmt.query(rusqlite::params_from_iter(params)).ok()?;
        while let Some(row) = q.next().ok()? {
            match row.get_ref(0).ok()? {
                ValueRef::Integer(n) => present.push(n),
                _ => return None,
            }
        }
        if !present.is_empty() {
            let sql = format!(
                "SELECT `id`, `itemId` FROM `media_files` AS `MediaFile` WHERE `MediaFile`.`itemId` IN ({}) AND `MediaFile`.`missingSince` IS NULL",
                marks(present.len())
            );
            let mut stmt = conn.prepare(&sql).ok()?;
            let mut q = stmt.query(rusqlite::params_from_iter(&present)).ok()?;
            while let Some(row) = q.next().ok()? {
                match (row.get_ref(0).ok()?, row.get_ref(1).ok()?) {
                    (ValueRef::Integer(id), ValueRef::Integer(item)) => {
                        files
                            .entry(item as u64)
                            .or_default()
                            .push(format!("LF{id}"));
                    }
                    _ => return None,
                }
            }
        }
    }
    let real: HashMap<&str, usize> = rows
        .iter()
        .enumerate()
        .map(|(i, r)| (media_id(r), i))
        .collect();
    // Mirrors by media id, in the order first set (a Map keeps the place of a key set twice).
    let mut mirrors: Vec<(String, Fields)> = Vec::new();
    for (_, group_key) in &own {
        let Some(group_key) = group_key.as_deref().filter(|g| !g.is_empty()) else {
            continue;
        };
        let group = by_group.get(group_key).cloned().unwrap_or_default();
        if group.len() < 2 {
            continue;
        }
        let mut in_group: Vec<usize> = Vec::new();
        for cid in &group {
            if let Some(list) = by_content.get(*cid) {
                in_group.extend(list);
            }
        }
        // The newest first, equal stamps in the order met.
        let mut stamps = Vec::new();
        for i in &in_group {
            stamps.push((*i, stamp(&rows[*i])?));
        }
        stamps.sort_by(|a, b| b.1.total_cmp(&a.1));
        let Some(&(newest_i, newest_stamp)) = stamps.first() else {
            continue;
        };
        let newest = &rows[newest_i];
        for cid in &group {
            let raw = cid
                .strip_prefix("movie_")
                .or_else(|| cid.strip_prefix("series_"))
                .unwrap_or(cid);
            let mut ids = vec![raw.to_string()];
            if cid.starts_with("movie_L") {
                let n = &raw[1..];
                let number = if n.is_empty() {
                    Some(0)
                } else if n.len() <= 15 && n.bytes().all(|b| b.is_ascii_digit()) {
                    n.parse::<u64>().ok()
                } else {
                    // Number("1e3"), Number("0x10"): not worked out here.
                    if n.bytes().any(|b| !b.is_ascii_digit()) && n.parse::<f64>().is_ok() {
                        return None;
                    }
                    None
                };
                if let Some(list) = number.and_then(|n| files.get(&n)) {
                    ids.extend(list.iter().cloned());
                }
            }
            for id in ids {
                if let Some(&i) = real.get(id.as_str())
                    && stamp(&rows[i])? >= newest_stamp
                {
                    continue;
                }
                let slot = mirrors.iter().position(|(m, _)| *m == id);
                if let Some(p) = slot
                    && stamp(&mirrors[p].1)? >= newest_stamp
                {
                    continue;
                }
                let mut mirror = newest.clone();
                let mut meta = match meta_of(newest) {
                    J::Obj(f) => f.clone(),
                    J::Null => Vec::new(),
                    // Spread of text or a list: left to Node.
                    _ => return None,
                };
                set(&mut meta, "mirrorOf", J::Str(media_id(newest).to_string()));
                set(&mut mirror, "mediaId", J::Str(id.clone()));
                set(&mut mirror, "meta", J::Obj(js_order(meta)));
                match slot {
                    Some(p) => mirrors[p].1 = mirror,
                    None => mirrors.push((id, mirror)),
                }
            }
        }
    }
    if mirrors.is_empty() {
        return Some(rows);
    }
    let taken: HashSet<&str> = mirrors.iter().map(|(id, _)| id.as_str()).collect();
    let mut out: Vec<Fields> = rows
        .iter()
        .filter(|r| !taken.contains(media_id(r)))
        .cloned()
        .collect();
    out.extend(mirrors.into_iter().map(|(_, r)| r));
    Some(out)
}

/// The route's own changes and the body: GET /api/user/progress for `user`.
pub fn progress(conn: &Connection, user: i64, images: &ImageCtx) -> Option<Outcome> {
    // getActiveProfileId: the active profile's id, else 1 (also for an id of 0).
    let profile = crate::catalog_groups::active_profile(conn)?
        .filter(|id| *id != 0)
        .unwrap_or(1);
    let mut rows = rows_of(conn, user, profile)?;
    for row in &mut rows {
        let Some((_, J::Obj(meta))) = row.iter_mut().find(|(k, _)| k == "meta") else {
            continue;
        };
        if let Some(J::Str(shot)) = field(meta, "screenshot_uri") {
            let proxied = if shot.is_empty() {
                String::new()
            } else {
                proxied_image_url(shot, images)?
            };
            set(meta, "screenshot_uri", J::Str(proxied));
        }
    }
    let mut rows = with_mirrors(conn, rows)?;
    // The title's wide art for Continue Watching cards.
    let mut ids: Vec<&str> = Vec::new();
    for row in &rows {
        if let Some(J::Str(c)) = prop(meta_of(row), "catalogId")
            && (c.starts_with("movie_") || c.starts_with("series_"))
            && !ids.contains(&c.as_str())
        {
            ids.push(c);
        }
    }
    if !ids.is_empty() {
        if ids.len() > MAX_BOUND {
            return None;
        }
        let sql = format!(
            "SELECT `id`, `backdropHd`, `backdrop` FROM `content_meta` AS `ContentMeta` WHERE `ContentMeta`.`id` IN ({})",
            marks(ids.len())
        );
        let mut stmt = conn.prepare(&sql).ok()?;
        let mut q = stmt.query(rusqlite::params_from_iter(&ids)).ok()?;
        let mut art: HashMap<String, String> = HashMap::new();
        while let Some(r) = q.next().ok()? {
            let id = text_column(r.get_ref(0).ok()?)??;
            let hd = text_column(r.get_ref(1).ok()?)?.filter(|s| !s.is_empty());
            let sd = text_column(r.get_ref(2).ok()?)?.filter(|s| !s.is_empty());
            if let Some(a) = hd.or(sd) {
                art.insert(id, a);
            }
        }
        for row in &mut rows {
            let Some(J::Str(c)) = prop(meta_of(row), "catalogId") else {
                continue;
            };
            if let Some(a) = art.get(c.as_str()) {
                let url = proxied_image_url(a, images)?;
                row.push(("backdrop_path".to_string(), J::Str(url)));
            }
        }
    }
    let mut json = String::from("[");
    for (i, row) in rows.into_iter().enumerate() {
        if i > 0 {
            json.push(',');
        }
        write(&J::Obj(row), &mut json)?;
    }
    json.push(']');
    Some(reply(StatusCode::OK, json))
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::catalog_route::tests::fill;
    use crate::secret::Secret;
    use serde_json::Value;

    #[test]
    fn only_the_plain_request_is_read() {
        assert_eq!(Asked::read(PATH, None), Some(Asked));
        assert_eq!(Asked::read(PATH, Some("")), Some(Asked));
        assert_eq!(Asked::read(PATH, Some("x=1")), None);
        assert_eq!(Asked::read("/api/user/progress/5", None), None);
    }

    #[test]
    fn json_keeps_javascripts_key_order() {
        let text = r#"{"b":1,"10":2,"a":{"x":1.5,"2":0,"1":-0},"2":3,"b":4,"é":"é😀"}"#;
        let Ok(v) = parse(text) else { panic!("parse") };
        let mut out = String::new();
        write(&v, &mut out).unwrap();
        assert_eq!(
            out,
            r#"{"2":3,"10":2,"b":4,"a":{"1":0,"2":0,"x":1.5},"é":"é😀"}"#
        );
        assert!(matches!(parse("{bad"), Err(Bad::Invalid)));
        assert_eq!(iso(1_797_933_600_250), "2026-12-22T10:00:00.250Z");
        for (text, want) in [
            // A letter cut in half, alone, before another escape, and before a whole one.
            (r#""\ud800""#, r#""\ud800""#),
            (r#"{"\uD83C":"a\uDFAC\n"}"#, r#"{"\ud83c":"a\udfac\n"}"#),
            (r#""\ud83c\ud83d\ude00""#, "\"\\ud83c\u{1f600}\""),
            (r#""\ufdd0beef""#, "\"\u{fdd0}beef\""),
            ("[1e21,1e-7,-1.5e+300]", "[1e+21,1e-7,-1.5e+300]"),
            ("[0.000001,123456.789]", "[0.000001,123456.789]"),
            ("[1e999]", "[null]"),
        ] {
            let Ok(v) = parse(text) else { panic!("{text}") };
            let mut out = String::new();
            write(&v, &mut out).unwrap();
            assert_eq!(out, want, "{text}");
        }
        let stamp = |text: &str| number_or_zero(Some(&J::Str(text.into())));
        assert_eq!(stamp("2026-12-22T10:00:00.250Z"), Some(0.0));
        assert_eq!(stamp(" 7.5 "), Some(7.5));
    }

    #[test]
    fn answers_match_nodes_route() {
        let dir = portalcast_base::testing::cases();
        let text = std::fs::read_to_string(dir.join("progress.json")).unwrap();
        let data: Value = serde_json::from_str(&text).unwrap();
        let secret = Secret::from_value(data["secret"].as_str().unwrap());
        let conn = Connection::open_in_memory().unwrap();
        conn.execute_batch(include_str!("../../../schema/schema.sql"))
            .unwrap();
        fill(&conn, &data["tables"]);
        let mut answered = 0;
        for case in data["cases"].as_array().unwrap() {
            let label = format!("{}: user {}", case["name"], case["user"]);
            let images = ImageCtx {
                origin: case["origin"].as_str().unwrap(),
                secret: &secret,
                image_cache: case["imageCacheGb"].as_f64().unwrap() > 0.0,
            };
            conn.execute("DELETE FROM config_profiles", []).unwrap();
            if let Some(id) = case["activeProfile"].as_i64() {
                conn.execute(
                    "INSERT INTO config_profiles (id, name, isActive, createdAt, updatedAt) VALUES (?1, 'p', 1, '', '')",
                    [id],
                )
                .unwrap();
            }
            let got = progress(&conn, case["user"].as_i64().unwrap(), &images);
            let got = got.expect(&label);
            assert_eq!(got.status.as_u16(), 200, "{label}");
            assert_eq!(got.json, case["body"].as_str().unwrap(), "{label}");
            answered += 1;
        }
        assert!(answered >= 12, "{answered} answered");
    }
}
