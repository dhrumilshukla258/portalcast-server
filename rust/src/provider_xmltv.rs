//! The XMLTV guide of an M3U profile (src/providers/m3u/xmltv.ts), read as it is downloaded: it can be
//! hundreds of MB. Kept are the programmes from 6 hours ago to 48 hours ahead, 200 per channel at most,
//! and the channels' names, for a playlist's channels that name no guide id.
//! rust/tests/cases/provider-xmltv.json holds what Node's own code makes of many guides.
//!
//! - It looks for whole elements and nothing else, as Node does: this is no XML parser, and guides are often
//!   no proper XML. What has begun waits for its end; what never ends is dropped once it is 1 MB long.
//! - Held packed: a programme is three numbers and a place in one text, a title that comes again is there
//!   once.
//!
//! Better than Node on purpose (`rust` in the recording): an element that closes itself (`<programme …/>`)
//! does not take the next one's title and place; a character code that is none becomes U+FFFD instead of
//! failing the whole guide. Half a surrogate pair is U+FFFD too. And what never ends really is dropped.

#![allow(dead_code)] // provider_m3u.rs will use it

use crate::provider_m3u_parse::{Cut, Span, Text, is_space, is_word, piece};
use crate::provider_xtream::days_to;
use crate::settings::js_trim;
use std::collections::HashMap;
use std::collections::hash_map::RandomState;
use std::hash::BuildHasher;
use std::ops::Range;

const HOUR: i64 = 3600;
const BEFORE: i64 = 6 * HOUR;
const AHEAD: i64 = 48 * HOUR;
/// A programme without an end that can be read.
const HALF_AN_HOUR: i64 = 1800;
const MOST_PER_CHANNEL: u32 = 200;
const TITLE_UNITS: usize = 300;
/// No element is longer: what waits for its end beyond this is junk.
const LONGEST: usize = 1 << 20;

/// Seconds since 1970.
pub struct Programme {
    pub start: i64,
    pub stop: i64,
    pub title: Span,
}

pub struct Guide {
    text: String,
    /// By channel, in order of their start.
    programmes: Vec<Programme>,
    channels: HashMap<Box<str>, Range<u32>>,
    /// A channel's name in lower case, and the channel's id.
    names: HashMap<Box<str>, Box<str>>,
    /// Milliseconds since 1970.
    pub built_at: u64,
}

impl Guide {
    pub fn title(&self, programme: &Programme) -> &str {
        piece(&self.text, programme.title)
    }

    /// None: the guide has nothing for this channel.
    pub fn of(&self, channel: &str) -> Option<&[Programme]> {
        let at = self.channels.get(channel)?;
        Some(&self.programmes[at.start as usize..at.end as usize])
    }

    /// The channel that has this name, given in lower case. It may have no programmes.
    pub fn named(&self, name: &str) -> Option<&str> {
        self.names.get(name).map(|id| &**id)
    }

    pub fn channels(&self) -> usize {
        self.channels.len()
    }

    /// What it holds, in bytes; the tables' own cost is estimated.
    pub fn held(&self) -> usize {
        const ENTRY: usize = 32;
        let ids: usize = self.channels.keys().map(|id| id.len() + ENTRY).sum();
        let names = self.names.iter();
        let names: usize = names.map(|(a, b)| a.len() + b.len() + ENTRY).sum();
        self.text.capacity() + self.programmes.capacity() * size_of::<Programme>() + ids + names
    }
}

struct Row {
    /// The channel's place in the order they came.
    channel: u32,
    programme: Programme,
}

/// Reads a guide as it comes: `push` each piece, then `finish`.
pub struct Reader {
    /// What has come and is not done with.
    rest: Vec<u8>,
    from: i64,
    to: i64,
    text: Text,
    rows: Vec<Row>,
    /// Each channel's place, and how many programmes it has.
    channels: HashMap<Box<str>, (u32, u32)>,
    names: HashMap<Box<str>, Box<str>>,
    /// Titles that are there already, by their hash.
    titles: HashMap<u64, Span>,
    hasher: RandomState,
}

impl Reader {
    /// `now`: seconds since 1970, when the download begins.
    pub fn new(now: i64) -> Reader {
        Reader {
            rest: Vec::new(),
            from: now - BEFORE,
            to: now + AHEAD,
            text: Text::default(),
            rows: Vec::new(),
            channels: HashMap::new(),
            names: HashMap::new(),
            titles: HashMap::new(),
            hasher: RandomState::new(),
        }
    }

    pub fn push(&mut self, piece: &[u8]) {
        self.take_in(piece);
        let mut rest = std::mem::take(&mut self.rest);
        let done = self.scan(&rest);
        rest.drain(..done);
        if rest.len() > LONGEST {
            // What began last may still end; if it is that long itself, it never will.
            let last = rest.iter().rposition(|b| *b == b'<');
            let last = last.filter(|at| rest.len() - at <= LONGEST);
            rest.drain(..last.unwrap_or(rest.len()));
        }
        self.rest = rest;
    }

    /// A line's end is `\n` alone, as Node reads the file.
    fn take_in(&mut self, piece: &[u8]) {
        if piece.first() == Some(&b'\n') && self.rest.last() == Some(&b'\r') {
            self.rest.pop();
        }
        let mut left = piece;
        while let Some(at) = left.windows(2).position(|two| two == b"\r\n") {
            self.rest.extend_from_slice(&left[..at]);
            left = &left[at + 1..];
        }
        self.rest.extend_from_slice(left);
    }

    /// Reads the whole elements in `text`; gives where the last one ends.
    fn scan(&mut self, text: &[u8]) -> usize {
        let (mut at, mut done) = (0, 0);
        while let Some(open) = find(text, at, b"<") {
            at = open + 1;
            let name: &[u8] = match &text[at..] {
                rest if is_named(rest, b"programme") => b"programme",
                rest if is_named(rest, b"channel") => b"channel",
                _ => continue,
            };
            let after_name = at + name.len();
            let Some(end) = find(text, after_name, b">") else {
                break;
            };
            let attributes = &text[after_name..end];
            if attributes.ends_with(b"/") {
                // It has neither a title nor a name in it.
                (at, done) = (end + 1, end + 1);
                continue;
            }
            // Without an end, now or for ever: the elements after it are read all the same.
            let close: &[u8] = match name {
                b"channel" => b"</channel>",
                _ => b"</programme>",
            };
            let Some(body_end) = find(text, end + 1, close) else {
                continue;
            };
            let attributes = String::from_utf8_lossy(attributes);
            let body = String::from_utf8_lossy(&text[end + 1..body_end]);
            if name == b"channel" {
                self.channel(&attributes, &body);
            } else {
                self.programme(&attributes, &body);
            }
            (at, done) = (body_end + close.len(), body_end + close.len());
        }
        done
    }

    fn channel(&mut self, attributes: &str, body: &str) {
        let id = attribute(attributes, "id");
        if id.is_empty() {
            return;
        }
        let mut rest = body;
        while let Some((name, end)) = element(rest, "display-name") {
            let name = decoded(name).to_lowercase();
            if !name.is_empty() && !self.names.contains_key(name.as_str()) {
                self.names.insert(name.into(), id.into());
            }
            rest = &rest[end..];
        }
    }

    fn programme(&mut self, attributes: &str, body: &str) {
        let id = attribute(attributes, "channel");
        let start = time_of(attribute(attributes, "start"));
        let (false, Some(start)) = (id.is_empty(), start) else {
            return;
        };
        let stop = time_of(attribute(attributes, "stop")).unwrap_or(start + HALF_AN_HOUR);
        if stop < self.from || start > self.to {
            return;
        }
        let title = element(body, "title").map_or("", |(title, _)| title);
        let title = Cut::at(&decoded(title), TITLE_UNITS).text;
        if title.is_empty() {
            return;
        }
        if !self.channels.contains_key(id) {
            let place = self.channels.len() as u32;
            self.channels.insert(id.into(), (place, 0));
        }
        let Some((channel, count)) = self.channels.get_mut(id) else {
            return;
        };
        if *count >= MOST_PER_CHANNEL {
            return;
        }
        *count += 1;
        let channel = *channel;
        let title = self.kept(&title);
        let programme = Programme { start, stop, title };
        self.rows.push(Row { channel, programme });
    }

    /// The title's place, a new one only when it was not there.
    fn kept(&mut self, title: &str) -> Span {
        let hash = self.hasher.hash_one(title);
        if let Some(span) = self.titles.get(&hash)
            && piece(&self.text.all, *span) == title
        {
            return *span;
        }
        let span = self.text.keep(title);
        self.titles.insert(hash, span);
        span
    }

    /// Err: its titles are more than can be held.
    pub fn finish(mut self, now_ms: u64) -> Result<Guide, &'static str> {
        if self.text.is_full {
            return Err("the guide is too large");
        }
        // Those that start together stay in the order they came.
        self.rows
            .sort_by_key(|row| (row.channel, row.programme.start));
        let text = self.text.all;
        // Real guides list some twice.
        self.rows.dedup_by(|row, before| {
            let (a, b) = (&row.programme, &before.programme);
            row.channel == before.channel
                && a.start == b.start
                && piece(&text, a.title) == piece(&text, b.title)
        });
        let mut ends = vec![Range::<u32>::default(); self.channels.len()];
        for (i, row) in self.rows.iter().enumerate() {
            let place = &mut ends[row.channel as usize];
            if place.end == 0 {
                place.start = i as u32;
            }
            place.end = i as u32 + 1;
        }
        let channels = self.channels.into_iter();
        let channels = channels.map(|(id, (place, _))| (id, ends[place as usize].clone()));
        let mut programmes: Vec<Programme> =
            self.rows.into_iter().map(|row| row.programme).collect();
        programmes.shrink_to_fit();
        let mut text = text;
        text.shrink_to_fit();
        Ok(Guide {
            programmes,
            channels: channels.collect(),
            names: self.names,
            built_at: now_ms,
            text,
        })
    }
}

/// Where `what` stands next, from `at` on.
fn find(text: &[u8], at: usize, what: &[u8]) -> Option<usize> {
    let mut from = at;
    loop {
        let first = text.get(from..)?.iter().position(|b| *b == what[0])?;
        from += first;
        if text[from..].starts_with(what) {
            return Some(from);
        }
        from += 1;
    }
}

/// Whether a tag's name begins here. At the very end it may still go on: then it is looked at again.
fn is_named(text: &[u8], name: &[u8]) -> bool {
    text.starts_with(name) && text.get(name.len()).is_some_and(|b| !is_word(*b))
}

/// The first `<name …>` with its `</name>`: what is between, and where it ends.
fn element<'a>(text: &'a str, name: &str) -> Option<(&'a str, usize)> {
    let bytes = text.as_bytes();
    let mut at = 0;
    loop {
        let open = find(bytes, at, b"<")? + 1;
        at = open;
        if !is_named(&bytes[open..], name.as_bytes()) {
            continue;
        }
        let start = find(bytes, open + name.len(), b">")? + 1;
        let close = format!("</{name}>");
        let end = find(bytes, start, close.as_bytes())?;
        return Some((&text[start..end], end + close.len()));
    }
}

/// `name="value"`, else `name='value'`, the first of each; "" when there is none.
fn attribute<'a>(tag: &'a str, name: &str) -> &'a str {
    let of = |quote: char| {
        tag.match_indices(name).find_map(|(at, _)| {
            if at > 0 && is_word(tag.as_bytes()[at - 1]) {
                return None;
            }
            let rest = tag[at + name.len()..].trim_start_matches(is_space);
            let rest = rest.strip_prefix('=')?.trim_start_matches(is_space);
            let (value, _) = rest.strip_prefix(quote)?.split_once(quote)?;
            Some(value)
        })
    };
    of('"').or_else(|| of('\'')).unwrap_or_default()
}

/// "20261024190000 +0100" as seconds since 1970; None when it can't be read.
fn time_of(text: &str) -> Option<i64> {
    let text = js_trim(text);
    let two_in = |text: &str, at: usize| -> Option<i64> {
        let digits = text.as_bytes().get(at..at + 2)?;
        let is_number = digits.iter().all(u8::is_ascii_digit);
        is_number.then(|| i64::from(digits[0] - b'0') * 10 + i64::from(digits[1] - b'0'))
    };
    let two = |at: usize| two_in(text, at);
    let year = two(0)? * 100 + two(2)?;
    let (month, day, hour, minute) = (two(4)?, two(6)?, two(8)?, two(10)?);
    let (second, at) = match two(12) {
        Some(second) => (second, 14),
        None => (0, 12),
    };
    // JavaScript takes the years 0 to 99 for 1900 to 1999, and the 13th month for the next January.
    let year = if year < 100 { year + 1900 } else { year };
    let days = days_to(year, month, day);
    let utc = days * 24 * HOUR + hour * HOUR + minute * 60 + second;
    let zone = text[at..].trim_start_matches(is_space);
    let sign = match zone.as_bytes().first() {
        Some(b'+') => 1,
        Some(b'-') => -1,
        _ => return Some(utc),
    };
    let Some(hours) = two_in(zone, 1) else {
        return Some(utc);
    };
    let minutes = two_in(zone, 3).unwrap_or(0);
    Some(utc - sign * (hours * HOUR + minutes * 60))
}

/// A text without its marks: CDATA, character codes, the five names; trimmed.
fn decoded(text: &str) -> String {
    let mut text = without_cdata(text);
    if text.contains('&') {
        text = with_characters(&text, true);
        text = with_characters(&text, false);
        for (name, character) in [
            ("&quot;", "\""),
            ("&apos;", "'"),
            ("&lt;", "<"),
            ("&gt;", ">"),
            ("&amp;", "&"),
        ] {
            if text.contains(name) {
                text = text.replace(name, character);
            }
        }
    }
    js_trim(&text).to_string()
}

fn without_cdata(text: &str) -> String {
    const OPEN: &str = "<![CDATA[";
    const CLOSE: &str = "]]>";
    let mut out = String::with_capacity(text.len());
    let mut rest = text;
    while let Some((before, after)) = rest.split_once(OPEN)
        && let Some((inside, after)) = after.split_once(CLOSE)
    {
        out.push_str(before);
        out.push_str(inside);
        rest = after;
    }
    out.push_str(rest);
    out
}

/// `&#x41;` (`is_hex`) or `&#65;` as the character. A code that is none, and half a pair without its other
/// half, becomes U+FFFD.
fn with_characters(text: &str, is_hex: bool) -> String {
    let mut out = String::with_capacity(text.len());
    let mut rest = text;
    // The first half of a pair, when the last thing was one.
    let mut half: Option<u32> = None;
    while let Some(at) = rest.find("&#") {
        let Some((code, len)) = code_at(&rest[at..], is_hex) else {
            flush(&mut half, &mut out);
            out.push_str(&rest[..at + 2]);
            rest = &rest[at + 2..];
            continue;
        };
        if at > 0 {
            flush(&mut half, &mut out);
            out.push_str(&rest[..at]);
        }
        rest = &rest[at + len..];
        match (half, code) {
            (Some(high), 0xdc00..0xe000) => {
                let whole = 0x10000 + ((high - 0xd800) << 10) + (code - 0xdc00);
                out.push(char::from_u32(whole).unwrap_or(char::REPLACEMENT_CHARACTER));
                half = None;
            }
            (_, 0xd800..0xdc00) => {
                flush(&mut half, &mut out);
                half = Some(code);
            }
            _ => {
                flush(&mut half, &mut out);
                out.push(char::from_u32(code).unwrap_or(char::REPLACEMENT_CHARACTER));
            }
        }
    }
    flush(&mut half, &mut out);
    out.push_str(rest);
    out
}

/// A half that stays alone.
fn flush(half: &mut Option<u32>, out: &mut String) {
    if half.take().is_some() {
        out.push(char::REPLACEMENT_CHARACTER);
    }
}

/// The code of `&#…;` at the start of `text`, and how long it is written. A number too large for any
/// character is one that is none.
fn code_at(text: &str, is_hex: bool) -> Option<(u32, usize)> {
    let digits = &text[2..];
    let (digits, radix) = match is_hex {
        true => (digits.strip_prefix(['x', 'X'])?, 16),
        false => (digits, 10),
    };
    let len = digits
        .bytes()
        .take_while(|b| char::from(*b).is_digit(radix));
    let len = len.count();
    if len == 0 || digits.as_bytes().get(len) != Some(&b';') {
        return None;
    }
    let code = u32::from_str_radix(&digits[..len], radix).unwrap_or(u32::MAX);
    Some((code, text.len() - digits.len() + len + 1))
}

#[cfg(test)]
#[path = "provider_xmltv_tests.rs"]
mod tests;
