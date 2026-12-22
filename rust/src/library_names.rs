#![allow(dead_code)] // wired by the lead
//! File and folder names in My Library, read as Jellyfin reads them (src/content/library/naming.ts):
//!
//!   Inception (2010) [tmdbid-27205]/Inception (2010) - 2160p.mkv
//!   Inception (2010)/Inception (2010).en.forced.srt
//!   Inception.2010.1080p.BluRay.x264-GROUP.mkv
//!   The Office (2005)/Season 01/The Office S01E02 - Diversity Day.mkv
//!
//! rust/tests/cases/library-scan.json is recorded from Node. Every name is read in a time that grows with
//! its length only: the `regex` crate does not go back, and Node's patterns that need it are written out.
//! Letters are matched as JavaScript's `/i` does: only a to z have two forms.

use crate::match_rules::is_space;
use crate::settings::js_trim;
use regex::Regex;
use std::sync::LazyLock;

const MAX_SAFE: i64 = (1 << 53) - 1;

const VIDEO: [&str; 13] = [
    ".mkv", ".mp4", ".m4v", ".avi", ".mov", ".ts", ".m2ts", ".webm", ".wmv", ".mpg", ".mpeg",
    ".flv", ".3gp",
];
const SUBTITLE: [&str; 5] = [".srt", ".ass", ".ssa", ".vtt", ".sub"];
/// Folders Jellyfin treats as extras: never read for titles.
const EXTRA_FOLDERS: [&str; 16] = [
    "behind the scenes",
    "deleted scenes",
    "interviews",
    "featurettes",
    "scenes",
    "shorts",
    "trailers",
    "theme-music",
    "backdrops",
    "extras",
    "other",
    "samples",
    "sample",
    "specials",
    "@eadir",
    ".trickplay",
];
/// Ends of file names Jellyfin treats as extras, after one of `-._ `.
const EXTRA_ENDS: [&str; 12] = [
    "trailer",
    "sample",
    "behindthescenes",
    "deleted",
    "deletedscene",
    "featurette",
    "interview",
    "scene",
    "short",
    "extra",
    "other",
    "clip",
];

/// JavaScript's `\s`, inside a class.
const SPACES: &str = r"\t\n\x0B\x0C\r \u{A0}\u{1680}\u{2000}-\u{200A}\u{2028}\u{2029}\u{202F}\u{205F}\u{3000}\u{FEFF}";

/// `~` in a class stands for `SPACES`.
fn pattern(text: &str) -> Regex {
    Regex::new(&text.replace('~', SPACES)).expect("library name pattern")
}

static TMDB: LazyLock<Regex> =
    LazyLock::new(|| pattern(r"[\[{][~]*(?i-u:tmdb(?:id)?)[~]*[-=][~]*([0-9]+)[~]*[\]}]"));
static IMDB: LazyLock<Regex> =
    LazyLock::new(|| pattern(r"[\[{][~]*(?i-u:imdb(?:id)?)[~]*[-=][~]*((?i-u:tt)[0-9]+)[~]*[\]}]"));
static IN_BRACKETS: LazyLock<Regex> = LazyLock::new(|| pattern(r"[\[{][^\]}]*[\]}]"));
static RELEASED: LazyLock<Regex> = LazyLock::new(|| pattern(r"\((19[0-9]{2}|20[0-9]{2})\)"));
static QUALITY: LazyLock<Regex> = LazyLock::new(|| {
    pattern(
        r"(?-u:\b)(?i-u:2160p|1080p|1080i|720p|576p|480p|4k|uhd|hdr10\+?|hdr|dv|dolby ?vision|sdr|bluray|blu-ray|bdrip|brrip|web-?dl|webrip|web|hdtv|dvdrip|remux|x264|x265|h\.?264|h\.?265|hevc|avc|av1|10bit|8bit|aac|ac3|eac3|dts(?:-hd)?|truehd|atmos|ddp?5\.1|5\.1|7\.1|proper|repack|extended|unrated|imax|multi|dual audio)(?-u:\b)",
    )
});
static SEASON_NONE: LazyLock<Regex> =
    LazyLock::new(|| pattern(r"^(?:(?i-u:specials?|extras? season)|(?i-u:season)[~._-]*0+)$"));
static SEASON: LazyLock<Regex> = LazyLock::new(|| {
    pattern(r"^(?:(?i-u:season|series|staffel|saison|temporada|stagione)[~._-]*|[Ss])([0-9]{1,3})$")
});
static S01E02: LazyLock<Regex> = LazyLock::new(|| {
    pattern(
        r"(?-u:\b)[Ss]([0-9]{1,3})[~._-]?[Ee]([0-9]{1,4})(?:[~._-]?(?:-|[Ee])[~._-]?[Ee]?([0-9]{1,4}))?",
    )
});
static ONE_X_TWO: LazyLock<Regex> =
    LazyLock::new(|| pattern(r"(?-u:\b)([0-9]{1,2})[Xx]([0-9]{2,3})(?:-([0-9]{2,3}))?(?-u:\b)"));
static EPISODE: LazyLock<Regex> =
    LazyLock::new(|| pattern(r"(?-u:\b)(?i-u:E|Ep|Episode)[~._-]?([0-9]{1,4})(?-u:\b)"));

// ── file names ─────────────────────────────────────────────────────────────────

/// path.extname: with its dot, "" for none.
pub(crate) fn extension(name: &str) -> &str {
    match name.rfind('.') {
        None | Some(0) => "",
        _ if name == ".." => "",
        Some(at) => &name[at..],
    }
}

/// The name without it.
pub(crate) fn base(name: &str) -> &str {
    &name[..name.len() - extension(name).len()]
}

pub fn is_video(name: &str) -> bool {
    VIDEO.contains(&extension(name).to_lowercase().as_str())
}

pub(crate) fn is_subtitle(name: &str) -> bool {
    SUBTITLE.contains(&extension(name).to_lowercase().as_str())
}

pub(crate) fn is_extra_folder(name: &str) -> bool {
    EXTRA_FOLDERS.contains(&name.to_lowercase().as_str())
}

pub fn is_extra(name: &str) -> bool {
    let base = base(name).to_ascii_lowercase();
    base == "trailer"
        || base == "sample"
        || EXTRA_ENDS.iter().any(|end| {
            base.strip_suffix(end)
                .is_some_and(|rest| rest.ends_with(['-', '.', '_', ' ']))
        })
}

// ── titles ─────────────────────────────────────────────────────────────────────

#[derive(Clone, Debug, PartialEq)]
pub struct ParsedName {
    pub name: String,
    pub year: Option<String>,
    pub tmdb_id: Option<i64>,
    pub imdb_id: Option<String>,
}

/// A number this server can keep: Node keeps longer ones, rounded.
pub(crate) fn whole(digits: &str) -> Option<i64> {
    digits.parse().ok().filter(|n| *n <= MAX_SAFE)
}

fn number(digits: Option<regex::Match<'_>>) -> Option<i64> {
    whole(digits?.as_str())
}

fn is_year(text: &[u8]) -> bool {
    matches!(text, [b'1', b'9', c, d] | [b'2', b'0', c, d] if c.is_ascii_digit() && d.is_ascii_digit())
}

/// The last year that stands alone, and where the space before it begins; none when it is the whole
/// beginning of the name.
fn last_year(text: &str) -> Option<(usize, &str)> {
    let year_at = |at: usize| {
        let year = text.as_bytes().get(at..at + 4).filter(|y| is_year(y))?;
        let is_alone = text[at + year.len()..].chars().next().is_none_or(is_space);
        is_alone.then(|| &text[at..at + 4])
    };
    let mut spaces = text.char_indices().rev().filter(|(_, c)| is_space(*c));
    spaces
        .find_map(|(at, c)| Some((at, year_at(at + c.len_utf8())?)))
        .filter(|(at, _)| *at > 0)
}

/// `replace(/\s{2,}/g, " ").trim()`
fn collapse(text: &str) -> String {
    let mut out = String::with_capacity(text.len());
    let mut rest = text;
    while let Some(at) = rest.find(is_space) {
        out.push_str(&rest[..at]);
        let after = rest[at..].trim_start_matches(is_space);
        let spaces = &rest[at..rest.len() - after.len()];
        out.push_str(if spaces.chars().count() > 1 {
            " "
        } else {
            spaces
        });
        rest = after;
    }
    out.push_str(rest);
    js_trim(&out).to_string()
}

fn spaced(text: &str) -> String {
    text.replace(['.', '_'], " ")
}

/// Name, year and ids of a folder's or file's name, its extension removed.
pub fn parse_title(raw: &str) -> ParsedName {
    let tmdb_id = TMDB.captures(raw).and_then(|m| number(m.get(1)));
    let imdb_id = IMDB.captures(raw).map(|m| m[1].to_string());
    let mut s = IN_BRACKETS.replace_all(raw, " ").into_owned();
    let mut year = None;
    let released = RELEASED.captures(&s);
    let released = released.and_then(|m| Some((m[1].to_string(), m.get(0)?.start())));
    if let Some((found, at)) = released {
        year = Some(found);
        s.truncate(at);
        s = spaced(&s);
    } else {
        s = spaced(&s);
        if let Some((at, found)) = last_year(&s).map(|(at, y)| (at, y.to_string())) {
            year = Some(found);
            s.truncate(at);
        }
    }
    if let Some(at) = QUALITY.find(&s).map(|m| m.start()).filter(|at| *at > 0) {
        s.truncate(at);
    }
    // A dash left at the end.
    let head = s.trim_end_matches(is_space).strip_suffix('-');
    if let Some(head) = head.filter(|head| head.ends_with(is_space)) {
        s = head.trim_end_matches(is_space).to_string();
    }
    let mut name = collapse(&s);
    if name.is_empty() {
        name = js_trim(raw).to_string();
    }
    ParsedName {
        name,
        year,
        tmdb_id,
        imdb_id,
    }
}

/// `text.slice(before.length)`, counted as JavaScript counts.
fn after<'a>(text: &'a str, before: &str) -> &'a str {
    let mut left = before.encode_utf16().count();
    let end = text.char_indices().find(|(_, c)| {
        let is_past = left == 0;
        left = left.saturating_sub(c.len_utf16());
        is_past
    });
    end.map_or("", |(at, _)| &text[at..])
}

pub(crate) fn begins_with(text: &str, start: &str) -> bool {
    text.to_lowercase().starts_with(&start.to_lowercase())
}

/// What tells a version from the others of its folder: what follows the folder's name. None: nothing does,
/// or the file is named otherwise.
pub fn version_label(file_base: &str, folder: &str) -> Option<String> {
    if !begins_with(file_base, folder) {
        return None;
    }
    let rest = after(file_base, folder)
        .trim_start_matches(|c: char| is_space(c) || matches!(c, '-' | '.' | '_'));
    let inner = rest.strip_prefix('[').and_then(|r| r.strip_suffix(']'));
    let is_line = |text: &&str| !text.contains(['\n', '\r', '\u{2028}', '\u{2029}']);
    let label = js_trim(inner.filter(is_line).unwrap_or(rest));
    (!label.is_empty()).then(|| label.to_string())
}

#[derive(Clone, Debug, PartialEq)]
pub struct Subtitle {
    pub language: Option<String>,
    pub is_forced: bool,
}

/// "Movie.en.forced.srt" beside "Movie.mkv". None: it belongs to another film.
pub fn parse_subtitle(file: &str, video_base: &str) -> Option<Subtitle> {
    let base = base(file);
    if !begins_with(base, video_base) {
        return None;
    }
    let tags: Vec<String> = after(base, video_base)
        .split(|c: char| is_space(c) || matches!(c, '.' | '_' | '-'))
        .filter(|tag| !tag.is_empty())
        .map(str::to_lowercase)
        .collect();
    let is_language = |tag: &&String| {
        matches!(tag.len(), 2 | 3)
            && tag.bytes().all(|b| b.is_ascii_lowercase())
            && !matches!(tag.as_str(), "sdh" | "cc" | "hi")
    };
    Some(Subtitle {
        language: tags.iter().find(is_language).cloned(),
        is_forced: tags.iter().any(|tag| tag == "forced"),
    })
}

// ── series ─────────────────────────────────────────────────────────────────────

/// "Season 01" is 1, "Specials" 0.
pub fn season_of_folder(name: &str) -> Option<i64> {
    let name = js_trim(name);
    if SEASON_NONE.is_match(name) {
        return Some(0);
    }
    number(SEASON.captures(name)?.get(1))
}

#[derive(Clone, Debug, PartialEq)]
pub struct ParsedEpisode {
    pub season: i64,
    pub episode: i64,
    /// The last one of a file with several.
    pub end: Option<i64>,
    pub title: Option<String>,
}

fn episode_title(rest: &str) -> Option<String> {
    let is_mark = |c: char| is_space(c) || matches!(c, '.' | '_' | '-' | '–');
    let rest = rest.trim_start_matches(|c: char| is_mark(c) || c == ':');
    let mut s = if rest.contains(is_space) {
        rest.to_string()
    } else {
        spaced(rest)
    };
    if let Some(at) = QUALITY.find(&s).map(|m| m.start()) {
        s.truncate(at);
    }
    let title = collapse(s.trim_end_matches(is_mark));
    let is_number = title.bytes().all(|b| b.is_ascii_digit());
    (!is_number).then_some(title)
}

/// `season`: its folder's.
pub fn parse_episode(base: &str, season: Option<i64>) -> Option<ParsedEpisode> {
    for form in [&S01E02, &ONE_X_TWO] {
        if let Some(m) = form.captures(base) {
            return Some(ParsedEpisode {
                season: number(m.get(1))?,
                episode: number(m.get(2))?,
                end: number(m.get(3)),
                title: episode_title(&base[m.get(0)?.end()..]),
            });
        }
    }
    let season = season?;
    let (episode, end) = match EPISODE.captures(base) {
        Some(m) => (number(m.get(1))?, m.get(0)?.end()),
        None => {
            let digits = base.bytes().take(3).take_while(u8::is_ascii_digit).count();
            let next = base[digits..].chars().next();
            let is_alone = next.is_none_or(|c: char| is_space(c) || matches!(c, '.' | '_' | '-'));
            (whole(&base[..digits]).filter(|_| is_alone)?, digits)
        }
    };
    Some(ParsedEpisode {
        season,
        episode,
        end: None,
        title: episode_title(&base[end..]),
    })
}

#[cfg(test)]
pub(crate) mod tests {
    use super::*;
    use serde_json::{Value, json};
    use std::path::Path;

    pub(crate) fn recorded(part: &str) -> Vec<Value> {
        let file = Path::new(env!("CARGO_MANIFEST_DIR")).join("rust/tests/cases/library-scan.json");
        let all: Value = serde_json::from_str(&std::fs::read_to_string(file).unwrap()).unwrap();
        let cases = all["pure"][part].as_array().unwrap().clone();
        assert!(!cases.is_empty(), "{part}");
        cases
    }

    fn text(v: &Value) -> &str {
        v.as_str().unwrap()
    }

    #[test]
    fn titles_are_read_as_node_reads_them() {
        for case in recorded("titles") {
            let p = parse_title(text(&case[0]));
            let got =
                json!({ "name": p.name, "year": p.year, "tmdbId": p.tmdb_id, "imdbId": p.imdb_id });
            assert_eq!(got, case[1], "{}", case[0]);
        }
    }

    #[test]
    fn files_are_read_as_node_reads_them() {
        for case in recorded("files") {
            let name = text(&case[0]);
            assert_eq!(json!([name, is_video(name), is_extra(name)]), case);
        }
        for case in recorded("versions") {
            let got = version_label(text(&case[0]), text(&case[1]));
            assert_eq!(json!(got), case[2], "{case}");
        }
        for case in recorded("subtitles") {
            let got = parse_subtitle(text(&case[0]), text(&case[1]))
                .map(|s| json!({ "language": s.language, "forced": s.is_forced }));
            assert_eq!(json!(got), case[2], "{case}");
        }
    }

    #[test]
    fn episodes_are_read_as_node_reads_them() {
        for case in recorded("seasons") {
            assert_eq!(json!(season_of_folder(text(&case[0]))), case[1], "{case}");
        }
        for case in recorded("episodes") {
            let got = parse_episode(text(&case[0]), case[1].as_i64()).map(|e| {
                json!({ "season": e.season, "episode": e.episode, "episodeEnd": e.end, "title": e.title })
            });
            assert_eq!(json!(got), case[2], "{case}");
        }
    }

    #[test]
    fn a_long_name_takes_no_longer_than_its_length() {
        let began = std::time::Instant::now();
        for piece in ["[", " ", " -", "S1", "2001 ", "[tmdb-", "\u{3000}", "9"] {
            let name = piece.repeat(20_000);
            parse_title(&name);
            parse_episode(&name, Some(1));
            season_of_folder(&name);
            version_label(&name, piece);
            parse_subtitle(&name, piece);
        }
        assert!(began.elapsed().as_secs() < 20, "{:?}", began.elapsed());
    }
}
