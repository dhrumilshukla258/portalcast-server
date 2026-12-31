#![allow(dead_code)] // wired by the lead
//! Kodi's and Jellyfin's NFO files (src/content/library/nfo.ts): movie.nfo, tvshow.nfo, <episode>.nfo.
//! rust/tests/cases/library-scan.json is recorded from Node.
//!
//! A small reader of tags, no XML library, as in Node: only text is taken, no address in it is ever asked
//! for, and an entity is one of five names or a number, so none can grow. A text is gone through once for
//! each tag, however it is made. What is kept of it is bounded (`TEXT_MAX`, `PLOT_MAX`, `LIST_MAX`): Node
//! keeps all of it.
//!
//! Not as Node: a character number past the last one (`&#99999999;`) stays as it is written. Node drops the
//! whole file for it.

use crate::js_json::json_str;
use crate::js_number::js_number;
use crate::library_names::whole;
use crate::match_rules::{self, is_space};
use crate::settings::js_trim;
use serde_json::Value;
use std::cmp::Ordering;
use std::collections::HashSet;
use std::ops::Range;

/// The most that is read of a file, in JavaScript's units (scanner.ts readNfo).
const NFO_MAX: usize = 512 * 1024;
/// No longer text of these many units is longer than this in bytes.
pub const NFO_BYTES_MAX: u64 = 3 * NFO_MAX as u64;
const TEXT_MAX: usize = 2_000;
const PLOT_MAX: usize = 20_000;
const LIST_MAX: usize = 500;

#[derive(Clone, Debug, PartialEq)]
pub struct Actor {
    pub name: String,
    pub role: Option<String>,
    pub order: f64,
}

/// nfo.ts NfoData; jellyfin.ts nfoOf gives the same of a Jellyfin title.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct Nfo {
    pub title: Option<String>,
    pub original_title: Option<String>,
    pub plot: Option<String>,
    pub tagline: Option<String>,
    pub year: Option<String>,
    pub premiered: Option<String>,
    pub rating: Option<f64>,
    pub mpaa: Option<String>,
    pub runtime: Option<i64>,
    pub tmdb_id: Option<i64>,
    pub imdb_id: Option<String>,
    pub tvdb_id: Option<String>,
    pub genres: Vec<String>,
    pub countries: Vec<String>,
    pub studios: Vec<String>,
    pub directors: Vec<String>,
    pub writers: Vec<String>,
    pub actors: Vec<Actor>,
    pub collection: Option<String>,
    pub is_locked: bool,
}

// ── tags ───────────────────────────────────────────────────────────────────────

/// Where `word` begins from `from` on; a to z in either form.
fn find(text: &str, word: &str, from: usize) -> Option<usize> {
    let (text, word) = (text.as_bytes(), word.as_bytes());
    let first = *word.first()?;
    let mut at = from;
    loop {
        at += text
            .get(at..)?
            .iter()
            .position(|b| b.eq_ignore_ascii_case(&first))?;
        let there = text.get(at..at + word.len())?;
        if there.eq_ignore_ascii_case(word) {
            return Some(at);
        }
        at += 1;
    }
}

fn is_at(text: &str, word: &str, at: usize) -> bool {
    let there = text.as_bytes().get(at..at + word.len());
    there.is_some_and(|there| there.eq_ignore_ascii_case(word.as_bytes()))
}

/// The next `<tag ...>...</tag>` from `from` on, and what is in it.
fn next_block(xml: &str, tag: &str, from: usize) -> Option<(Range<usize>, Range<usize>)> {
    let (open, close) = (format!("<{tag}"), format!("</{tag}>"));
    let mut at = from;
    loop {
        let start = find(xml, &open, at)?;
        at = start + open.len();
        let next = xml[at..].chars().next()?;
        if next != '>' && !is_space(next) {
            continue;
        }
        // What does not end here ends for no later one either.
        let inner = at + xml[at..].find('>')? + 1;
        let end = find(xml, &close, inner)?;
        return Some((start..end + close.len(), inner..end));
    }
}

/// What is in each of these tags, without the empty ones.
fn all(xml: &str, tag: &str) -> Vec<String> {
    let mut out = Vec::new();
    let mut at = 0;
    while out.len() < LIST_MAX
        && let Some((block, inner)) = next_block(xml, tag, at)
    {
        at = block.end;
        let text = decode(&xml[inner]);
        if !text.is_empty() {
            out.push(text);
        }
    }
    out
}

/// The first of these tags that says something.
fn one(xml: &str, tags: &[&str]) -> Option<String> {
    tags.iter().find_map(|tag| {
        let mut at = 0;
        while let Some((block, inner)) = next_block(xml, tag, at) {
            at = block.end;
            let text = decode(&xml[inner]);
            if !text.is_empty() {
                return Some(text);
            }
        }
        None
    })
}

fn without(xml: &str, tag: &str) -> String {
    let mut out = String::with_capacity(xml.len());
    let mut at = 0;
    while let Some((block, _)) = next_block(xml, tag, at) {
        out.push_str(&xml[at..block.start]);
        at = block.end;
    }
    out.push_str(&xml[at..]);
    out
}

/// The character `&#...;` or `&name;` at the start of `text` stands for, and its length. None: it is text.
fn entity(text: &str) -> Option<(char, usize)> {
    let end = text.bytes().skip(1).take(64);
    let end = 1 + end
        .take_while(|b| b.is_ascii_alphanumeric() || *b == b'#')
        .count();
    if text.as_bytes().get(end) != Some(&b';') {
        return None;
    }
    let name = text[1..end].to_ascii_lowercase();
    let known = match name.as_str() {
        "amp" => '&',
        "lt" => '<',
        "gt" => '>',
        "quot" => '"',
        "apos" => '\'',
        _ => {
            let digits = name.strip_prefix('#')?;
            let code = match digits.strip_prefix('x') {
                Some(hex) => u32::from_str_radix(hex, 16).ok()?,
                // parseInt: as far as it is a number.
                None if digits.bytes().all(|b| b.is_ascii_hexdigit()) => {
                    let numbers = digits.bytes().take_while(u8::is_ascii_digit).count();
                    digits[..numbers].parse().ok()?
                }
                None => return None,
            };
            if code > u32::from(char::MAX) {
                return None;
            }
            // Half of a pair: no text can hold it.
            char::from_u32(code).unwrap_or(char::REPLACEMENT_CHARACTER)
        }
    };
    Some((known, end + 1))
}

fn decode(text: &str) -> String {
    const OPEN: &str = "<![CDATA[";
    const CLOSE: &str = "]]>";
    let mut plain = String::with_capacity(text.len());
    let mut rest = text;
    while let Some(at) = rest.find(OPEN)
        && let Some(length) = rest[at + OPEN.len()..].find(CLOSE)
    {
        let inner = at + OPEN.len();
        plain.push_str(&rest[..at]);
        plain.push_str(&rest[inner..inner + length]);
        rest = &rest[inner + length + CLOSE.len()..];
    }
    plain.push_str(rest);

    let mut out = String::with_capacity(plain.len());
    let mut rest = plain.as_str();
    while let Some(at) = rest.find('&') {
        out.push_str(&rest[..at]);
        rest = &rest[at..];
        let length = match entity(rest) {
            Some((c, length)) => {
                out.push(c);
                length
            }
            None => {
                out.push('&');
                1
            }
        };
        rest = &rest[length..];
    }
    out.push_str(rest);
    js_trim(&out).to_string()
}

/// `<uniqueid type="tmdb">12</uniqueid>`
fn unique_id(xml: &str, kind: &str) -> Option<String> {
    const OPEN: &str = "<uniqueid";
    const CLOSE: &str = "</uniqueid>";
    let mut at = 0;
    loop {
        let head = find(xml, OPEN, at)? + OPEN.len();
        let inner = head + xml[head..].find('>')? + 1;
        // Another one that begins before this '>' says no more than this one.
        at = inner;
        let is_asked = ["\"\"", "''", "\"'", "'\""].iter().any(|marks| {
            let word = format!("type={}{kind}{}", &marks[..1], &marks[1..]);
            find(&xml[head..inner], &word, 0).is_some()
        });
        let text = xml[inner..].split('<').next().unwrap_or("");
        if is_asked && !text.is_empty() && is_at(xml, CLOSE, inner + text.len()) {
            return Some(decode(text));
        }
    }
}

/// `<lockdata>true</lockdata>`
fn is_locked(xml: &str) -> bool {
    const OPEN: &str = "<lockdata>";
    let mut at = 0;
    while let Some(start) = find(xml, OPEN, at) {
        at = start + OPEN.len();
        let text = xml[at..].split('<').next().unwrap_or("");
        at += text.len();
        if is_at(xml, "</lockdata>", at) && js_trim(text).eq_ignore_ascii_case("true") {
            return true;
        }
    }
    false
}

// ── what they say ──────────────────────────────────────────────────────────────

/// At most `max` characters.
fn cut(mut text: String, max: usize) -> String {
    if let Some((at, _)) = text.char_indices().nth(max) {
        text.truncate(at);
    }
    text
}

fn short(text: String) -> String {
    cut(text, TEXT_MAX)
}

fn is_digits(text: &str) -> bool {
    !text.is_empty() && text.bytes().all(|b| b.is_ascii_digit())
}

pub fn is_imdb_id(text: &str) -> bool {
    text.strip_prefix("tt").is_some_and(is_digits)
}

fn is_date(text: &str) -> bool {
    let b = text.as_bytes();
    b.len() >= 10
        && b[..10].iter().enumerate().all(|(i, b)| match i {
            4 | 7 => *b == b'-',
            _ => b.is_ascii_digit(),
        })
}

/// `Number(text)`, 0 for none; NaN where this does not read it.
fn number(text: Option<String>) -> f64 {
    text.map_or(0.0, |t| match_rules::js_number(&t).unwrap_or(f64::NAN))
}

/// Math.round.
fn round(n: f64) -> f64 {
    (n + 0.5).floor()
}

/// Trimmed, none empty, each once.
fn unique(texts: impl IntoIterator<Item = String>) -> Vec<String> {
    let mut seen = HashSet::new();
    texts
        .into_iter()
        .map(|t| short(js_trim(&t).to_string()))
        .filter(|t| !t.is_empty() && seen.insert(t.clone()))
        .take(LIST_MAX)
        .collect()
}

fn actors(xml: &str) -> Vec<Actor> {
    let is_actor = |kind: String| {
        let kind = kind.to_ascii_lowercase();
        kind.contains("actor") || kind.contains("guest")
    };
    let mut out: Vec<Actor> = Vec::new();
    for (i, text) in all(xml, "actor").into_iter().enumerate() {
        let Some(name) = one(&text, &["name"]) else {
            continue;
        };
        if !one(&text, &["type"]).is_none_or(is_actor) {
            continue;
        }
        // None given: its place in the file, not 0.
        let order = one(&text, &["sortorder", "order"]).map_or(f64::NAN, |t| number(Some(t)));
        out.push(Actor {
            name: short(name),
            role: one(&text, &["role"]).map(short),
            order: if order.is_finite() { order } else { i as f64 },
        });
    }
    out.sort_by(|a, b| a.order.partial_cmp(&b.order).unwrap_or(Ordering::Equal));
    out
}

/// nfo.ts parseNfoFull.
pub fn parse_nfo(raw: &str) -> Nfo {
    let mut units = 0;
    let end = raw.char_indices().find_map(|(at, c)| {
        units += c.len_utf16();
        (units > NFO_MAX).then_some(at)
    });
    let raw = &raw[..end.unwrap_or(raw.len())];
    let xml = raw.strip_prefix('\u{feff}').unwrap_or(raw);
    // An actor's <name>, or a stream's <title>, is not the title's.
    let mut flat = xml.to_string();
    for nested in ["actor", "fileinfo", "set", "art", "ratings"] {
        flat = without(&flat, nested);
    }
    let set = one(xml, &["set"]);
    let first = |tags: &[&str]| one(&flat, tags);
    let text = |tags: &[&str]| one(&flat, tags).map(short);

    let tmdb = unique_id(xml, "tmdb").or_else(|| first(&["tmdbid"]));
    let imdb = unique_id(xml, "imdb")
        .or_else(|| first(&["imdbid", "imdb_id"]))
        .or_else(|| first(&["id"]));
    let tvdb = unique_id(xml, "tvdb").or_else(|| first(&["tvdbid"]));
    let premiered = first(&["premiered", "aired", "releasedate"]);
    let year = first(&["year"])
        .or_else(|| premiered.as_ref().map(|p| p.chars().take(4).collect()))
        .filter(|y| y.len() == 4 && is_digits(y));
    let rating = number(first(&["rating"]));
    let runtime = number(first(&["runtime"]));
    let genres = all(&flat, "genre");
    let mut writers = all(&flat, "writer");
    writers.extend(all(&flat, "credits"));
    Nfo {
        title: text(&["title"]),
        original_title: text(&["originaltitle"]),
        plot: first(&["plot", "outline"]).map(|p| cut(p, PLOT_MAX)),
        tagline: text(&["tagline"]),
        year,
        premiered: premiered
            .filter(|p| is_date(p))
            .map(|p| p[..10].to_string()),
        rating: (rating > 0.0 && rating <= 10.0).then(|| round(rating * 10.0) / 10.0),
        mpaa: text(&["mpaa"]).map(|rated| {
            let has_word = rated
                .get(..5)
                .is_some_and(|w| w.eq_ignore_ascii_case("rated"));
            let rest = if has_word { &rated[5..] } else { "" };
            if rest.starts_with(is_space) {
                rest.trim_start_matches(is_space).to_string()
            } else {
                rated
            }
        }),
        runtime: (runtime > 0.0 && runtime < 1e9).then(|| round(runtime) as i64),
        tmdb_id: tmdb.filter(|n| is_digits(n)).and_then(|n| whole(&n)),
        imdb_id: imdb.filter(|n| is_imdb_id(n)).map(short),
        tvdb_id: tvdb.filter(|n| is_digits(n)).map(short),
        genres: unique(genres.iter().flat_map(|g| g.split('/')).map(str::to_string)),
        countries: unique(all(&flat, "country")),
        studios: unique(all(&flat, "studio")),
        directors: unique(all(&flat, "director")),
        writers: unique(writers),
        actors: actors(xml),
        collection: set
            .and_then(|set| one(&set, &["name"]).or_else(|| (!set.contains('<')).then_some(set)))
            .map(short),
        is_locked: is_locked(xml),
    }
}

// ── as it is stored ────────────────────────────────────────────────────────────

fn text_json(text: &Option<String>) -> String {
    text.as_deref().map_or("null".into(), json_str)
}

fn whole_json(n: Option<i64>) -> String {
    n.map_or("null".into(), |n| n.to_string())
}

fn number_json(n: Option<f64>) -> String {
    n.and_then(js_number).unwrap_or_else(|| "null".into())
}

fn list_json(texts: &[String]) -> String {
    let texts: Vec<String> = texts.iter().map(|t| json_str(t)).collect();
    format!("[{}]", texts.join(","))
}

fn object(fields: &[(&str, String)]) -> String {
    let fields: Vec<String> = fields.iter().map(|(k, v)| format!("\"{k}\":{v}")).collect();
    format!("{{{}}}", fields.join(","))
}

impl Nfo {
    /// local_items.nfo, as Node writes it.
    pub fn to_json(&self) -> String {
        let actors: Vec<String> = self
            .actors
            .iter()
            .map(|a| {
                object(&[
                    ("name", json_str(&a.name)),
                    ("role", text_json(&a.role)),
                    ("order", js_number(a.order).unwrap_or_else(|| "0".into())),
                ])
            })
            .collect();
        object(&[
            ("title", text_json(&self.title)),
            ("originalTitle", text_json(&self.original_title)),
            ("plot", text_json(&self.plot)),
            ("tagline", text_json(&self.tagline)),
            ("year", text_json(&self.year)),
            ("premiered", text_json(&self.premiered)),
            ("rating", number_json(self.rating)),
            ("mpaa", text_json(&self.mpaa)),
            ("runtime", whole_json(self.runtime)),
            ("tmdbId", whole_json(self.tmdb_id)),
            ("imdbId", text_json(&self.imdb_id)),
            ("tvdbId", text_json(&self.tvdb_id)),
            ("genres", list_json(&self.genres)),
            ("countries", list_json(&self.countries)),
            ("studios", list_json(&self.studios)),
            ("directors", list_json(&self.directors)),
            ("writers", list_json(&self.writers)),
            ("actors", format!("[{}]", actors.join(","))),
            ("collection", text_json(&self.collection)),
            ("locked", self.is_locked.to_string()),
        ])
    }

    /// media_files.nfo: what an episode's page shows of its own file.
    pub fn episode_json(&self) -> String {
        object(&[
            ("title", text_json(&self.title)),
            ("plot", text_json(&self.plot)),
            ("rating", number_json(self.rating)),
            ("premiered", text_json(&self.premiered)),
            ("runtime", whole_json(self.runtime)),
            ("directors", list_json(&self.directors)),
        ])
    }

    /// A stored one. None: it is not one.
    pub fn from_json(json: &str) -> Option<Nfo> {
        let v: Value = serde_json::from_str(json).ok()?;
        v.as_object()?;
        let text = |key: &str| v[key].as_str().map(str::to_string);
        let list = |key: &str| -> Vec<String> {
            let texts = v[key].as_array().into_iter().flatten();
            texts
                .filter_map(|t| t.as_str().map(str::to_string))
                .collect()
        };
        let whole = |key: &str| v[key].as_f64().map(|n| n as i64);
        let actors = v["actors"].as_array().into_iter().flatten();
        Some(Nfo {
            title: text("title"),
            original_title: text("originalTitle"),
            plot: text("plot"),
            tagline: text("tagline"),
            year: text("year"),
            premiered: text("premiered"),
            rating: v["rating"].as_f64(),
            mpaa: text("mpaa"),
            runtime: whole("runtime"),
            tmdb_id: whole("tmdbId"),
            imdb_id: text("imdbId"),
            tvdb_id: text("tvdbId"),
            genres: list("genres"),
            countries: list("countries"),
            studios: list("studios"),
            directors: list("directors"),
            writers: list("writers"),
            actors: actors
                .filter_map(|a| {
                    Some(Actor {
                        name: a["name"].as_str()?.to_string(),
                        role: a["role"].as_str().map(str::to_string),
                        order: a["order"].as_f64().unwrap_or(0.0),
                    })
                })
                .collect(),
            collection: text("collection"),
            is_locked: v["locked"] == true,
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::testing::recorded;

    #[test]
    fn nfo_files_are_read_as_node_reads_them() {
        for case in recorded("nfos") {
            let nfo = parse_nfo(case[0].as_str().unwrap());
            let json = nfo.to_json();
            assert_eq!(json, case[1].as_str().unwrap(), "{}", case[0]);
            assert_eq!(Nfo::from_json(&json), Some(nfo));
        }
    }

    #[test]
    fn an_id_is_read_whatever_the_case_of_its_attribute() {
        let nfo = parse_nfo("<movie><uniqueid TYPE=\"tmdb\">27205</uniqueid></movie>");
        assert_eq!(nfo.tmdb_id, Some(27205));
        let nfo = parse_nfo("<movie><uniqueid Type=\"imdb\">tt1375666</uniqueid></movie>");
        assert_eq!(nfo.imdb_id.as_deref(), Some("tt1375666"));
    }

    #[test]
    fn a_number_that_is_no_character_costs_nothing_else() {
        let nfo = parse_nfo("<plot>&#99999999999; &#xFFFFFFFF; &#xD800;</plot><title>T</title>");
        assert_eq!(nfo.title.as_deref(), Some("T"));
        assert_eq!(
            nfo.plot.as_deref(),
            Some("&#99999999999; &#xFFFFFFFF; \u{fffd}")
        );
    }

    #[test]
    fn no_file_takes_long_or_grows() {
        let began = std::time::Instant::now();
        for piece in [
            "<actor>",
            "<actor ",
            "<actor></actor>",
            "<actor><name>a</name></actor>",
            "<uniqueid type=\"tmdb\"",
            "<uniqueid>",
            "<uniqueid type=\"x\">",
            "<lockdata>",
            "<lockdata> ",
            "<title>",
            "<title> </title>",
            "<![CDATA[",
            "&",
            "&#",
            "&amp",
            "&amp;",
            "<",
            " ",
            "<genre>/////</genre>",
        ] {
            let nfo = parse_nfo(&piece.repeat(NFO_MAX / piece.len()));
            assert!(nfo.to_json().len() < 100_000, "{piece}");
            let in_a_tag = format!("<plot>{}</plot>", piece.repeat(50_000));
            assert!(parse_nfo(&in_a_tag).to_json().len() < 100_000, "{piece}");
        }
        assert!(began.elapsed().as_secs() < 60, "{:?}", began.elapsed());
    }
}
