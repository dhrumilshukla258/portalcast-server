//! An M3U playlist as a library of channels, films and shows (src/providers/m3u/parse.ts): read line by
//! line as it is downloaded, held packed, and kept in the file Node keeps it in
//! (`<data>/m3u/library-<hash>.json`), which either side reads.
//!
//! - **The ids are Node's to the digit.** A 48-bit FNV-1a hash of an entry's kind, group and name (for an
//!   episode its show, season and number), over UTF-16 as JavaScript has it; the same once more in a list
//!   is `|1`, `|2`. A viewer's progress and lists hang on them. The link is not in them: some providers
//!   change links at every refresh. rust/tests/cases/provider-m3u.json holds what Node makes of many lists.
//! - One text holds all names and addresses; a row is numbers and places in it. What repeats the row
//!   before (a logo, a name) is held once.
//! - **An address may hold the account.** No Debug here, and nothing of it goes in a log.
//!
//! Otherwise than Node: half a surrogate pair, left when a name of more than 300 characters is cut, is
//! U+FFFD in the name. Its id is made with the half.

#![allow(dead_code)] // provider_m3u.rs will use it

use crate::provider_json::{entries, is_list, members, quoted};
use crate::provider_values::template;
use crate::settings::js_trim;
use regex::Regex;
use std::collections::HashMap;
use std::io::{self, Write};
use std::ops::Range;
use std::sync::LazyLock;

/// The most of a name and of a group's title, in UTF-16 units.
const NAME_UNITS: usize = 300;
const GROUP_UNITS: usize = 200;
const NO_GROUP: &str = "Uncategorized";
/// What stands for half a surrogate pair.
const HALF: char = char::REPLACEMENT_CHARACTER;

// ---- ids ------------------------------------------------------------------------------------------

/// FNV-1a over UTF-16 units, 64 bits wide.
#[derive(Clone, Copy)]
struct Hash(u64);

impl Hash {
    fn of(text: &str) -> Hash {
        Hash(0xcbf2_9ce4_8422_2325).text(text)
    }

    fn unit(self, unit: u16) -> Hash {
        Hash((self.0 ^ u64::from(unit)).wrapping_mul(0x100_0000_01b3))
    }

    fn text(self, text: &str) -> Hash {
        text.encode_utf16().fold(self, Hash::unit)
    }

    fn cut(self, text: &Cut) -> Hash {
        let hash = self.text(text.whole());
        text.half.map_or(hash, |half| hash.unit(half))
    }

    /// parse.ts idOf: a positive number of 48 bits.
    fn id(self) -> u64 {
        match self.0 & 0xffff_ffff_ffff {
            0 => 1,
            id => id,
        }
    }
}

/// `text.slice(0, units)`.
pub(crate) struct Cut {
    /// With U+FFFD for half a pair at its end.
    pub(crate) text: String,
    half: Option<u16>,
}

impl Cut {
    pub(crate) fn at(text: &str, units: usize) -> Cut {
        let mut left = units;
        for (at, c) in text.char_indices() {
            let len = c.len_utf16();
            if len <= left {
                left -= len;
                continue;
            }
            // `left` is 1 only when a pair is cut in two.
            let half = (left == 1).then(|| c.encode_utf16(&mut [0; 2])[0]);
            let mut text = text[..at].to_string();
            if half.is_some() {
                text.push(HALF);
            }
            return Cut { text, half };
        }
        Cut {
            text: text.to_string(),
            half: None,
        }
    }

    /// Without the half pair.
    fn whole(&self) -> &str {
        match self.half {
            Some(_) => &self.text[..self.text.len() - HALF.len_utf8()],
            None => &self.text,
        }
    }
}

// ---- lines ----------------------------------------------------------------------------------------

/// JavaScript's `\s`.
pub(crate) fn is_space(c: char) -> bool {
    if c.is_ascii() {
        return matches!(c, '\t'..='\r' | ' ');
    }
    js_trim(c.encode_utf8(&mut [0; 4])).is_empty()
}

pub(crate) fn is_word(b: u8) -> bool {
    b.is_ascii_alphanumeric() || b == b'_'
}

/// The attributes `names` of a line, in one pass: `name="value"`, else `name=value` up to a space or a
/// comma; the first of each kind, wherever it stands. "" for one that is not there.
fn attributes<'a, const N: usize>(line: &'a str, names: [&str; N]) -> [&'a str; N] {
    let mut in_quotes: [Option<&'a str>; N] = [None; N];
    let mut bare: [Option<&'a str>; N] = [None; N];
    for (at, _) in line.match_indices('=') {
        let before = line[..at].trim_end_matches(is_space).as_bytes();
        let value = line[at + 1..].trim_start_matches(is_space);
        for (i, name) in names.iter().enumerate() {
            let Some(start) = before.len().checked_sub(name.len()) else {
                continue;
            };
            let is_it = before[start..].eq_ignore_ascii_case(name.as_bytes())
                && !(start > 0 && is_word(before[start - 1]));
            if !is_it {
                continue;
            }
            if in_quotes[i].is_none() {
                let quoted = value.strip_prefix('"').and_then(|v| v.split_once('"'));
                in_quotes[i] = quoted.map(|(value, _)| value);
            }
            if bare[i].is_none() {
                let end = value.find(|c| is_space(c) || c == ',');
                let value = &value[..end.unwrap_or(value.len())];
                bare[i] = (!value.is_empty()).then_some(value);
            }
        }
    }
    std::array::from_fn(|i| js_trim(in_quotes[i].or(bare[i]).unwrap_or_default()))
}

/// What stands after the first comma outside quotes.
fn title_of(line: &str) -> &str {
    let mut is_quoted = false;
    for (at, b) in line.bytes().enumerate() {
        match b {
            b'"' => is_quoted = !is_quoted,
            b',' if !is_quoted => return js_trim(&line[at + 1..]),
            _ => {}
        }
    }
    ""
}

fn is_link(line: &str) -> bool {
    const SCHEMES: [&str; 6] = [
        "http://", "https://", "rtmp://", "rtsp://", "udp://", "rtp://",
    ];
    SCHEMES.iter().any(|scheme| {
        let start = line.as_bytes().get(..scheme.len());
        start.is_some_and(|start| start.eq_ignore_ascii_case(scheme.as_bytes()))
    })
}

// ---- kinds ----------------------------------------------------------------------------------------

/// JavaScript's `\s` and `.` in a pattern; `B` is its `\b`, which knows ASCII letters only.
const S: &str =
    r"\t-\r \x{A0}\x{1680}\x{2000}-\x{200A}\x{2028}\x{2029}\x{202F}\x{205F}\x{3000}\x{FEFF}";
const DOT: &str = r"[^\n\r\x{2028}\x{2029}]";
const B: &str = r"(?-u:\b)";

fn compile(pattern: &str) -> Regex {
    Regex::new(pattern).expect("a pattern of parse.ts")
}

/// For a path in lower case.
static VIDEO: LazyLock<Regex> = LazyLock::new(|| {
    compile(r"\.(?:mp4|mkv|avi|mov|m4v|wmv|webm|mpe?g|flv|divx|xvid|3gp|ts\?vod)(?:[?#]|\z)")
});
/// "Show S01E02", "Show S01 E02"; or "Show 1x02".
static EPISODE: LazyLock<Regex> = LazyLock::new(|| {
    let first = format!(
        r"^({DOT}*?)[{S}._\-:|]*{B}[Ss]([0-9]{{1,2}})[{S}]*[._\- ]?[{S}]*[Ee]([0-9]{{1,4}}){B}"
    );
    let second = format!(r"^({DOT}*?)[{S}._\-:|]+([0-9]{{1,2}})[Xx]([0-9]{{1,3}}){B}");
    compile(&format!("{first}|{second}"))
});
static OF_SERIES: LazyLock<Regex> =
    LazyLock::new(|| compile(&format!("{B}(?i-u:series|tv shows?){B}")));
static NUMBER: LazyLock<Regex> = LazyLock::new(|| compile(&format!("{B}[Ee]([0-9]{{1,4}}){B}")));
static NUMBER_ON: LazyLock<Regex> =
    LazyLock::new(|| compile(&format!(r"[{S}]*{B}[Ee][0-9]{{1,4}}{B}{DOT}*\z")));

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Kind {
    Live,
    Movie,
    Episode,
}

/// parse.ts kindOf: the link's path says it, else `tvg-type`, else the link's file type.
fn kind_of(url: &str, tvg_type: &str, name: &str, group: &str) -> Kind {
    // Its patterns are blind to case for ASCII letters.
    let path = path_of(url).to_ascii_lowercase();
    if path.contains("/series/") {
        return Kind::Episode;
    }
    let is_movie = path.contains("/movie/") || path.contains("/movies/");
    if !is_movie && path.contains("/live/") {
        return Kind::Live;
    }
    let is_vod = is_movie
        || match tvg_type.to_lowercase().as_str() {
            "live" | "tv" => return Kind::Live,
            "movie" | "movies" | "vod" => true,
            "series" | "episode" => return Kind::Episode,
            _ => VIDEO.is_match(&path),
        };
    if !is_vod {
        return Kind::Live;
    }
    // Both patterns need one.
    let has_digit = name.bytes().any(|b| b.is_ascii_digit());
    let is_episode = has_digit
        && (EPISODE.is_match(name) || (OF_SERIES.is_match(group) && NUMBER.is_match(name)));
    if is_episode {
        Kind::Episode
    } else {
        Kind::Movie
    }
}

/// `url.replace(/^[a-z]+:\/\/[^/]+/i, "")`.
fn path_of(url: &str) -> &str {
    let Some((scheme, rest)) = url.split_once("://") else {
        return url;
    };
    let is_scheme = !scheme.is_empty() && scheme.bytes().all(|b| b.is_ascii_alphabetic());
    let end = rest.find('/').unwrap_or(rest.len());
    if is_scheme && end > 0 {
        &rest[end..]
    } else {
        url
    }
}

/// The name's show, season and episode: "Show S01E02 - Title" is ("Show", 1, 2).
fn episode_of(name: &str) -> Option<(&str, u32, u32)> {
    let found = EPISODE.captures(name)?;
    let group = |i: usize| found.get(i).or(found.get(i + 3)).map(|m| m.as_str());
    let is_edge = |c: char| is_space(c) || "._-:|([".contains(c);
    let show = group(1).unwrap_or_default().trim_end_matches(is_edge);
    let show = js_trim(show);
    let number = |i: usize| group(i).and_then(|text| text.parse().ok()).unwrap_or(0);
    (!show.is_empty()).then(|| (show, number(2), number(3)))
}

/// The end of a file's name, lower case; `mp4` when there is none.
fn ext_of(url: &str) -> String {
    // In JavaScript `.` stops at a line's end, which U+2028 is too.
    let from = url.rfind(['\u{2028}', '\u{2029}']).unwrap_or(0);
    let end = url[from..]
        .find(['?', '#'])
        .map_or(url.len(), |at| from + at);
    let ext = url[..end].rsplit_once('.').map_or("", |(_, ext)| ext);
    let is_one = (2..=5).contains(&ext.len()) && ext.bytes().all(|b| b.is_ascii_alphanumeric());
    if is_one {
        ext.to_ascii_lowercase()
    } else {
        "mp4".into()
    }
}

// ---- the library ----------------------------------------------------------------------------------

/// A piece of the library's text.
#[derive(Clone, Copy, Default, PartialEq, Eq)]
pub struct Span {
    at: u32,
    len: u32,
}

pub struct Group {
    pub id: u64,
    pub title: Span,
}

/// `group`: its place among the groups of its kind.
pub struct Channel {
    pub id: u64,
    pub name: Span,
    pub url: Span,
    pub logo: Span,
    pub tvg_id: Span,
    pub tvg_name: Span,
    pub group: u32,
}

pub struct Movie {
    pub id: u64,
    pub name: Span,
    pub url: Span,
    pub logo: Span,
    pub group: u32,
}

pub struct Show {
    pub id: u64,
    pub name: Span,
    pub logo: Span,
    pub group: u32,
    /// Its episodes, by season and number.
    pub episodes: Range<u32>,
}

pub struct Episode {
    pub id: u64,
    pub show: u32,
    pub season: u32,
    pub number: u32,
    pub name: Span,
    pub url: Span,
    pub logo: Span,
}

/// Ids with their rows, by id.
type Places = Box<[(u64, u32)]>;

pub struct Library {
    text: String,
    /// Milliseconds since 1970.
    pub built_at: u64,
    /// The guide the playlist names.
    pub guide_url: Option<String>,
    pub live_groups: Vec<Group>,
    pub channels: Vec<Channel>,
    pub movie_groups: Vec<Group>,
    pub movies: Vec<Movie>,
    pub series_groups: Vec<Group>,
    pub shows: Vec<Show>,
    pub episodes: Vec<Episode>,
    /// Of the channels, films, shows and episodes.
    by_id: [Places; 4],
}

fn places(ids: impl Iterator<Item = u64>) -> Places {
    let mut all: Vec<(u64, u32)> = ids.zip(0..).collect();
    // The rows of one id stay in their order.
    all.sort_unstable();
    all.into()
}

/// The row of an id as it is written in a question. Of two with one id the later counts, as in Node.
fn row_of(places: &Places, id: &str) -> Option<usize> {
    // "007" and "+7" are no ids.
    if id.starts_with(['0', '+']) {
        return None;
    }
    let n: u64 = id.parse().ok()?;
    let end = places.partition_point(|(other, _)| *other <= n);
    let (found, row) = *places.get(end.checked_sub(1)?)?;
    (found == n).then_some(row as usize)
}

impl Library {
    pub fn text(&self, span: Span) -> &str {
        piece(&self.text, span)
    }

    pub fn channel(&self, id: &str) -> Option<&Channel> {
        self.channels.get(row_of(&self.by_id[0], id)?)
    }

    pub fn movie(&self, id: &str) -> Option<&Movie> {
        self.movies.get(row_of(&self.by_id[1], id)?)
    }

    pub fn show(&self, id: &str) -> Option<&Show> {
        self.shows.get(row_of(&self.by_id[2], id)?)
    }

    pub fn episode(&self, id: &str) -> Option<&Episode> {
        self.episodes.get(row_of(&self.by_id[3], id)?)
    }

    pub fn episodes_of(&self, show: &Show) -> &[Episode] {
        &self.episodes[show.episodes.start as usize..show.episodes.end as usize]
    }

    /// What it holds, in bytes.
    pub fn held(&self) -> usize {
        fn of<T>(rows: &Vec<T>) -> usize {
            rows.capacity() * size_of::<T>()
        }
        let groups = of(&self.live_groups) + of(&self.movie_groups) + of(&self.series_groups);
        let rows = of(&self.channels) + of(&self.movies) + of(&self.shows) + of(&self.episodes);
        let ids: usize = self.by_id.iter().map(|ids| size_of_val(&**ids)).sum();
        self.text.capacity() + groups + rows + ids
    }

    /// As Node writes it (`JSON.stringify` of its library).
    pub fn write(&self, out: &mut dyn Write) -> io::Result<()> {
        let guide = self.guide_url.as_deref().map(quoted);
        let guide = guide.unwrap_or("null".into());
        write!(
            out,
            r#"{{"builtAt":{},"guideUrl":{guide},"liveGroups":["#,
            self.built_at
        )?;
        self.write_groups(out, &self.live_groups)?;
        write!(out, r#"],"channels":["#)?;
        for (i, c) in self.channels.iter().enumerate() {
            write!(
                out,
                r#"{}{{"id":"{}","name":{},"url":{},"logo":{},"groupId":"{}","tvgId":{},"tvgName":{},"number":{}}}"#,
                comma(i),
                c.id,
                self.json(c.name),
                self.json(c.url),
                self.json(c.logo),
                self.live_groups[c.group as usize].id,
                self.json(c.tvg_id),
                self.json(c.tvg_name),
                i + 1
            )?;
        }
        write!(out, r#"],"movieGroups":["#)?;
        self.write_groups(out, &self.movie_groups)?;
        write!(out, r#"],"movies":["#)?;
        for (i, m) in self.movies.iter().enumerate() {
            write!(
                out,
                r#"{}{{"id":"{}","name":{},"url":{},"logo":{},"groupId":"{}","ext":"{}"}}"#,
                comma(i),
                m.id,
                self.json(m.name),
                self.json(m.url),
                self.json(m.logo),
                self.movie_groups[m.group as usize].id,
                ext_of(self.text(m.url))
            )?;
        }
        write!(out, r#"],"seriesGroups":["#)?;
        self.write_groups(out, &self.series_groups)?;
        write!(out, r#"],"shows":["#)?;
        for (i, show) in self.shows.iter().enumerate() {
            self.write_show(out, i, show)?;
        }
        write!(out, "]}}")
    }

    fn json(&self, span: Span) -> String {
        quoted(self.text(span))
    }

    fn write_groups(&self, out: &mut dyn Write, groups: &[Group]) -> io::Result<()> {
        for (i, group) in groups.iter().enumerate() {
            let title = self.json(group.title);
            write!(
                out,
                r#"{}{{"id":"{}","title":{title}}}"#,
                comma(i),
                group.id
            )?;
        }
        Ok(())
    }

    fn write_show(&self, out: &mut dyn Write, i: usize, show: &Show) -> io::Result<()> {
        write!(
            out,
            r#"{}{{"id":"{}","name":{},"logo":{},"groupId":"{}","seasons":{{"#,
            comma(i),
            show.id,
            self.json(show.name),
            self.json(show.logo),
            self.series_groups[show.group as usize].id
        )?;
        let mut season = None;
        for e in self.episodes_of(show) {
            match season {
                Some(before) if before == e.season => write!(out, ",")?,
                Some(_) => write!(out, r#"],"{}":["#, e.season)?,
                None => write!(out, r#""{}":["#, e.season)?,
            }
            season = Some(e.season);
            write!(
                out,
                r#"{{"id":"{}","season":{},"episode":{},"name":{},"url":{},"logo":{},"ext":"{}"}}"#,
                e.id,
                e.season,
                e.number,
                self.json(e.name),
                self.json(e.url),
                self.json(e.logo),
                ext_of(self.text(e.url))
            )?;
        }
        // A show is made with its first episode.
        write!(out, "]}}}}")
    }

    /// From that file, whoever wrote it. None: it is not whole, or not such a one.
    pub fn read(json: &str) -> Option<Library> {
        if !json.ends_with("]}") {
            return None;
        }
        let mut made = Rows::default();
        let (mut built_at, mut guide_url) = (None, None);
        let (mut parts, mut end) = (0, 0);
        // The groups of a kind stand before what is in them.
        for (key, value) in members(json, 0)? {
            end = value.end;
            let value = &json[value];
            let list = || is_list(value).then(|| entries(value, 0)).flatten();
            parts += 1;
            match &json[key] {
                "\"builtAt\"" => built_at = value.parse().ok(),
                "\"guideUrl\"" => guide_url = text_of(value),
                "\"liveGroups\"" => made.groups[0].read(&mut made.text, value, list()?)?,
                "\"movieGroups\"" => made.groups[1].read(&mut made.text, value, list()?)?,
                "\"seriesGroups\"" => made.groups[2].read(&mut made.text, value, list()?)?,
                "\"channels\"" => list()?.try_for_each(|at| made.read_channel(&value[at]))?,
                "\"movies\"" => list()?.try_for_each(|at| made.read_movie(&value[at]))?,
                "\"shows\"" => list()?.try_for_each(|at| made.read_show(&value[at]))?,
                _ => parts -= 1,
            }
        }
        let is_whole = parts == 8 && &json[end..] == "}";
        made.library(built_at?, guide_url).filter(|_| is_whole)
    }
}

fn comma(i: usize) -> &'static str {
    if i == 0 { "" } else { "," }
}

pub(crate) fn piece(text: &str, span: Span) -> &str {
    let at = span.at as usize;
    &text[at..at + span.len as usize]
}

// ---- making one -----------------------------------------------------------------------------------

#[derive(Default)]
pub(crate) struct Text {
    pub(crate) all: String,
    /// It has more than places can name.
    pub(crate) is_full: bool,
}

impl Text {
    pub(crate) fn keep(&mut self, text: &str) -> Span {
        if text.is_empty() {
            return Span::default();
        }
        let end = u32::try_from(self.all.len() + text.len());
        let (Ok(end), Ok(len)) = (end, u32::try_from(text.len())) else {
            self.is_full = true;
            return Span::default();
        };
        self.all.push_str(text);
        Span { at: end - len, len }
    }

    /// Without a second copy when it is one of `others`.
    fn keep_or(&mut self, text: &str, others: &[Span]) -> Span {
        let is_same = |span: &&Span| piece(&self.all, **span) == text;
        match others.iter().find(is_same) {
            Some(span) => *span,
            None => self.keep(text),
        }
    }
}

/// The groups of a kind, in the order they came.
#[derive(Default)]
struct Groups {
    rows: Vec<Group>,
    /// By the hash of what the id is made from; those of a file by the id.
    places: HashMap<u64, u32>,
}

impl Groups {
    fn place(&mut self, text: &mut Text, kind: &str, title: &Cut) -> u32 {
        let hash = Hash::of("group|").text(kind).text("|").cut(title);
        let rows = &mut self.rows;
        *self.places.entry(hash.0).or_insert_with(|| {
            rows.push(Group {
                id: hash.id(),
                title: text.keep(&title.text),
            });
            rows.len() as u32 - 1
        })
    }

    fn read(
        &mut self,
        text: &mut Text,
        list: &str,
        entries: impl Iterator<Item = Range<usize>>,
    ) -> Option<()> {
        for at in entries {
            let [id, title] = fields(&list[at], ["\"id\"", "\"title\""])?;
            let id = id_of(id)?;
            self.places.insert(id, self.rows.len() as u32);
            let title = text.keep(&text_of(title)?);
            self.rows.push(Group { id, title });
        }
        Some(())
    }
}

/// The values of an object's fields, as JSON; None when one is missing.
fn fields<'a, const N: usize>(json: &'a str, names: [&str; N]) -> Option<[&'a str; N]> {
    let mut found: [Option<&'a str>; N] = [None; N];
    for (key, value) in members(json, 0)? {
        let key = &json[key];
        if let Some(i) = names.iter().position(|name| *name == key) {
            found[i] = Some(&json[value]);
        }
    }
    let mut out = [""; N];
    for (out, found) in out.iter_mut().zip(found) {
        *out = found?;
    }
    Some(out)
}

/// None: it is no text.
fn text_of(json: &str) -> Option<String> {
    if !json.starts_with('"') {
        return None;
    }
    template(Some(json)).ok()
}

/// An id, a text of digits.
fn id_of(json: &str) -> Option<u64> {
    json.strip_prefix('"')?.strip_suffix('"')?.parse().ok()
}

#[derive(Default)]
struct Rows {
    text: Text,
    /// Live, films, series.
    groups: [Groups; 3],
    channels: Vec<Channel>,
    movies: Vec<Movie>,
    shows: Vec<Show>,
    episodes: Vec<Episode>,
}

impl Rows {
    fn read_channel(&mut self, json: &str) -> Option<()> {
        let names = [
            "\"id\"",
            "\"groupId\"",
            "\"name\"",
            "\"url\"",
            "\"logo\"",
            "\"tvgId\"",
            "\"tvgName\"",
        ];
        let [id, group, name, url, logo, tvg_id, tvg_name] = fields(json, names)?;
        let group = *self.groups[0].places.get(&id_of(group)?)?;
        let (name, url, logo) = (text_of(name)?, text_of(url)?, text_of(logo)?);
        let (tvg_id, tvg_name) = (text_of(tvg_id)?, text_of(tvg_name)?);
        self.add_channel(id_of(id)?, group, [&name, &url, &logo, &tvg_id, &tvg_name]);
        Some(())
    }

    fn add_channel(&mut self, id: u64, group: u32, texts: [&str; 5]) {
        let [name, url, logo, tvg_id, tvg_name] = texts;
        let before = self.channels.last().map_or(Span::default(), |c| c.logo);
        let name = self.text.keep(name);
        self.channels.push(Channel {
            id,
            name,
            url: self.text.keep(url),
            logo: self.text.keep_or(logo, &[before]),
            tvg_id: self.text.keep_or(tvg_id, &[name]),
            tvg_name: self.text.keep_or(tvg_name, &[name]),
            group,
        });
    }

    fn read_movie(&mut self, json: &str) -> Option<()> {
        let names = ["\"id\"", "\"groupId\"", "\"name\"", "\"url\"", "\"logo\""];
        let [id, group, name, url, logo] = fields(json, names)?;
        let group = *self.groups[1].places.get(&id_of(group)?)?;
        let (name, url, logo) = (text_of(name)?, text_of(url)?, text_of(logo)?);
        self.add_movie(id_of(id)?, group, [&name, &url, &logo]);
        Some(())
    }

    fn add_movie(&mut self, id: u64, group: u32, [name, url, logo]: [&str; 3]) {
        let before = self.movies.last().map_or(Span::default(), |m| m.logo);
        self.movies.push(Movie {
            id,
            name: self.text.keep(name),
            url: self.text.keep(url),
            logo: self.text.keep_or(logo, &[before]),
            group,
        });
    }

    fn read_show(&mut self, json: &str) -> Option<()> {
        let names = [
            "\"id\"",
            "\"groupId\"",
            "\"name\"",
            "\"logo\"",
            "\"seasons\"",
        ];
        let [id, group, name, logo, seasons] = fields(json, names)?;
        let group = *self.groups[2].places.get(&id_of(group)?)?;
        let show = self.shows.len() as u32;
        self.shows.push(Show {
            id: id_of(id)?,
            name: self.text.keep(&text_of(name)?),
            logo: self.text.keep(&text_of(logo)?),
            group,
            episodes: 0..0,
        });
        let before = self.episodes.len();
        for (_, season) in members(seasons, 0)? {
            let season = &seasons[season];
            for at in entries(season, 0)? {
                self.read_episode(show, &season[at])?;
            }
        }
        // As `write_show` needs it.
        (self.episodes.len() > before).then_some(())
    }

    fn read_episode(&mut self, show: u32, json: &str) -> Option<()> {
        let names = [
            "\"id\"",
            "\"season\"",
            "\"episode\"",
            "\"name\"",
            "\"url\"",
            "\"logo\"",
        ];
        let [id, season, number, name, url, logo] = fields(json, names)?;
        let place = (show, season.parse().ok()?, number.parse().ok()?);
        let (name, url, logo) = (text_of(name)?, text_of(url)?, text_of(logo)?);
        self.add_episode(id_of(id)?, place, [&name, &url, &logo]);
        Some(())
    }

    fn add_episode(
        &mut self,
        id: u64,
        (show, season, number): (u32, u32, u32),
        [name, url, logo]: [&str; 3],
    ) {
        let of_show = self.shows[show as usize].logo;
        let before = self.episodes.last().map_or(of_show, |e| e.logo);
        self.episodes.push(Episode {
            id,
            show,
            season,
            number,
            name: self.text.keep(name),
            url: self.text.keep(url),
            logo: self.text.keep_or(logo, &[of_show, before]),
        });
    }

    /// None: it is larger than a library can be.
    fn library(mut self, built_at: u64, guide_url: Option<String>) -> Option<Library> {
        // Equal numbers stay in the order they came.
        self.episodes.sort_by_key(|e| (e.show, e.season, e.number));
        let mut at = 0;
        for (i, show) in self.shows.iter_mut().enumerate() {
            let rest = &self.episodes[at as usize..];
            let count = rest.iter().take_while(|e| e.show as usize == i).count();
            show.episodes = at..at + count as u32;
            at = show.episodes.end;
        }
        let by_id = [
            places(self.channels.iter().map(|c| c.id)),
            places(self.movies.iter().map(|m| m.id)),
            places(self.shows.iter().map(|s| s.id)),
            places(self.episodes.iter().map(|e| e.id)),
        ];
        // It is held for a day: what was reserved for more goes back.
        self.text.all.shrink_to_fit();
        self.channels.shrink_to_fit();
        self.movies.shrink_to_fit();
        self.shows.shrink_to_fit();
        self.episodes.shrink_to_fit();
        let [live, movie, series] = self.groups;
        let library = Library {
            text: self.text.all,
            built_at,
            guide_url,
            live_groups: live.rows,
            channels: self.channels,
            movie_groups: movie.rows,
            movies: self.movies,
            series_groups: series.rows,
            shows: self.shows,
            episodes: self.episodes,
            by_id,
        };
        (!self.text.is_full).then_some(library)
    }
}

/// Reads a playlist as it comes: `push` each piece, then `finish`.
#[derive(Default)]
pub struct Reader {
    /// The last line's beginning, until its end has come.
    rest: Vec<u8>,
    rows: Rows,
    guide_url: Option<String>,
    /// An `#EXTINF` line that waits for its link, and the `#EXTGRP` after it.
    pending: Option<(String, String)>,
    /// Shows by the hash of their group and name.
    shows: HashMap<u64, u32>,
    /// How often a key was there, by its hash.
    seen: HashMap<u64, u32>,
}

impl Reader {
    pub fn push(&mut self, piece: &[u8]) {
        let mut piece = piece;
        while let Some(end) = piece.iter().position(|b| *b == b'\n') {
            if self.rest.is_empty() {
                self.line(&String::from_utf8_lossy(&piece[..end]));
            } else {
                let mut whole = std::mem::take(&mut self.rest);
                whole.extend_from_slice(&piece[..end]);
                self.line(&String::from_utf8_lossy(&whole));
                whole.clear();
                self.rest = whole;
            }
            piece = &piece[end + 1..];
        }
        self.rest.extend_from_slice(piece);
    }

    /// How many entries there are so far.
    pub fn count(&self) -> usize {
        self.rows.channels.len() + self.rows.movies.len() + self.rows.episodes.len()
    }

    /// Err: it holds no entry (then it is no playlist), or too much.
    pub fn finish(mut self, now: u64) -> Result<Library, &'static str> {
        let rest = std::mem::take(&mut self.rest);
        self.line(&String::from_utf8_lossy(&rest));
        if self.count() == 0 {
            return Err("no entries (not an M3U playlist?)");
        }
        let library = self.rows.library(now, self.guide_url);
        library.ok_or("the playlist is too large")
    }

    fn line(&mut self, raw: &str) {
        // A byte order mark counts as a space.
        let line = js_trim(raw);
        if line.is_empty() {
            return;
        }
        if line.starts_with("#EXTM3U") {
            let [guide, other] = attributes(line, ["url-tvg", "x-tvg-url"]);
            let guide = if guide.is_empty() { other } else { guide };
            let first = js_trim(guide.split(',').next().unwrap_or_default());
            if !first.is_empty() {
                self.guide_url = Some(first.to_string());
            }
        } else if line.starts_with("#EXTINF") {
            self.pending = Some((line.to_string(), String::new()));
        } else if let Some(group) = line.strip_prefix("#EXTGRP:") {
            if let Some((_, pending)) = &mut self.pending {
                *pending = js_trim(group).to_string();
            }
        } else if !line.starts_with('#')
            && let Some((about, group)) = self.pending.take()
            && is_link(line)
        {
            self.entry(&about, &group, line);
        }
    }

    fn entry(&mut self, about: &str, group: &str, url: &str) {
        let names = ["group-title", "tvg-id", "tvg-logo", "tvg-name", "tvg-type"];
        let [title, tvg_id, logo, tvg_name, tvg_type] = attributes(about, names);
        let filled = |texts: [&str; 3]| -> String {
            let found = texts.into_iter().find(|text| !text.is_empty());
            found.unwrap_or_default().to_string()
        };
        let name = Cut::at(&filled([title_of(about), tvg_name, ""]), NAME_UNITS);
        if name.text.is_empty() {
            return;
        }
        let group = Cut::at(&filled([title, group, NO_GROUP]), GROUP_UNITS);
        let rows = &mut self.rows;
        // `live|group|name`, and the same for a film.
        let key = |kind: &str| Hash::of(kind).cut(&group).text("|").cut(&name);
        match kind_of(url, tvg_type, &name.text, &group.text) {
            Kind::Live => {
                let place = rows.groups[0].place(&mut rows.text, "live", &group);
                let id = unique(&mut self.seen, key("live|"));
                rows.add_channel(id, place, [&name.text, url, logo, tvg_id, tvg_name]);
            }
            Kind::Movie => {
                let place = rows.groups[1].place(&mut rows.text, "movie", &group);
                let id = unique(&mut self.seen, key("movie|"));
                rows.add_movie(id, place, [&name.text, url, logo]);
            }
            Kind::Episode => {
                let place = rows.groups[2].place(&mut rows.text, "series", &group);
                self.episode(place, &group, &name, [url, logo]);
            }
        }
    }

    fn episode(&mut self, place: u32, group: &Cut, name: &Cut, [url, logo]: [&str; 2]) {
        let title = ShowTitle::of(name);
        let hash = Hash::of("show|").cut(group).text("|");
        let hash = hash.text(&title.name.to_lowercase());
        let hash = title.half.map_or(hash, |half| hash.unit(half));
        let rows = &mut self.rows;
        let show = *self.shows.entry(hash.0).or_insert_with(|| {
            let mut shown = title.name.clone();
            shown.extend(title.half.map(|_| HALF));
            rows.shows.push(Show {
                id: hash.id(),
                name: rows.text.keep(&shown),
                logo: rows.text.keep(logo),
                group: place,
                episodes: 0..0,
            });
            rows.shows.len() as u32 - 1
        });
        let row = &mut rows.shows[show as usize];
        if row.logo == Span::default() && !logo.is_empty() {
            row.logo = rows.text.keep(logo);
        }
        let (season, number) = (title.season, title.number);
        let key = format!("ep|{}|{season}|{number}", row.id);
        let id = unique(&mut self.seen, Hash::of(&key));
        rows.add_episode(id, (show, season, number), [&name.text, url, logo]);
    }
}

/// What an episode's name says.
struct ShowTitle {
    name: String,
    /// Half a pair that belongs to its end.
    half: Option<u16>,
    season: u32,
    number: u32,
}

impl ShowTitle {
    fn of(name: &Cut) -> ShowTitle {
        let whole = name.whole();
        if let Some((show, season, number)) = episode_of(whole) {
            return ShowTitle {
                name: show.to_string(),
                half: None,
                season,
                number,
            };
        }
        // Without a season: what stands before "E05", or all of it.
        let number = NUMBER.captures(whole);
        let number = number.and_then(|found| found[1].parse().ok()).unwrap_or(1);
        let before = NUMBER_ON.replace(whole, "");
        let has_number = before.len() < whole.len();
        // Spaces before a half pair are not at the end.
        let show = match name.half {
            Some(_) if !has_number => before.trim_start_matches(is_space),
            _ => js_trim(&before),
        };
        let is_all = show.is_empty() && !(name.half.is_some() && !has_number);
        ShowTitle {
            name: if is_all { whole } else { show }.to_string(),
            half: name.half.filter(|_| !has_number || is_all),
            season: 1,
            number,
        }
    }
}

/// The id of a key: for the second one with it that of `key|1`, and so on.
fn unique(seen: &mut HashMap<u64, u32>, key: Hash) -> u64 {
    let count = seen.entry(key.0).or_default();
    let n = *count;
    *count += 1;
    match n {
        0 => key.id(),
        n => key.text(&format!("|{n}")).id(),
    }
}

#[cfg(test)]
#[path = "provider_m3u_parse_tests.rs"]
mod tests;
