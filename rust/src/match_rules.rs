#![allow(dead_code)] // wired by the lead
//! The rules by which a provider's title is matched to TMDB: the group key two copies of one
//! title share (src/content/metaEnrichment.ts groupKeyFor and displayNameOf), the searches made for
//! a name and the choice among TMDB's results (src/content/tmdb.ts tmdbQueries, titleYearOf,
//! pickResult). Pure: no network, no database. rust/tests/cases/match-rules.json is recorded from
//! Node's own functions (gen-match-rules.ts).
//!
//! Left to Node (None, counted by `left_to_node::why`): a name with U+017F or U+212A (the
//! case-insensitive patterns read them another way), an answer whose fields are not of the types
//! TMDB sends (a number where a name is, an object in a list of names), and a number written in a
//! form this does not read exactly. Where Node would throw, the answer is None as well.
//!
//! The value helpers at the top (`get`, `to_number`, `js_number` ...) are shared with tmdb_meta.rs
//! and imdb_match.rs.

use crate::left_to_node::why;
use crate::settings::js_trim;
use crate::title_clean::{Rules, compile, exact};
use regex::Regex;
use serde_json::{Number, Value};
use std::collections::{HashMap, HashSet};
use std::sync::LazyLock;

// ── JavaScript values ──────────────────────────────────────────────────────────

pub(crate) static NULL: Value = Value::Null;

/// `v[key]`: null for a missing key or a value that is not an object.
pub(crate) fn get<'a>(v: &'a Value, key: &str) -> &'a Value {
    v.get(key).unwrap_or(&NULL)
}

/// Leaves the answer to Node: a value of a type this does not read as Node does.
pub(crate) fn odd<T>() -> Option<T> {
    why("odd_value")
}

/// JavaScript's `\s`.
pub(crate) fn is_space(c: char) -> bool {
    matches!(
        c,
        '\t' | '\n' | '\u{b}' | '\u{c}' | '\r' | ' ' | '\u{a0}' | '\u{1680}' | '\u{2000}'
            ..='\u{200a}'
                | '\u{2028}'
                | '\u{2029}'
                | '\u{202f}'
                | '\u{205f}'
                | '\u{3000}'
                | '\u{feff}'
    )
}

/// The characters JavaScript's `.` does not match.
pub(crate) fn is_line_end(c: char) -> bool {
    matches!(c, '\n' | '\r' | '\u{2028}' | '\u{2029}')
}

/// A string's JavaScript length.
pub(crate) fn len16(s: &str) -> usize {
    s.encode_utf16().count()
}

fn valid_decimal(s: &str) -> bool {
    let b = s.as_bytes();
    let mut i = 0;
    let mut digits = 0;
    while i < b.len() && b[i].is_ascii_digit() {
        i += 1;
        digits += 1;
    }
    if i < b.len() && b[i] == b'.' {
        i += 1;
        while i < b.len() && b[i].is_ascii_digit() {
            i += 1;
            digits += 1;
        }
    }
    if digits == 0 {
        return false;
    }
    if i < b.len() && (b[i] == b'e' || b[i] == b'E') {
        i += 1;
        if i < b.len() && (b[i] == b'+' || b[i] == b'-') {
            i += 1;
        }
        let start = i;
        while i < b.len() && b[i].is_ascii_digit() {
            i += 1;
        }
        if i == start {
            return false;
        }
    }
    i == b.len()
}

/// `Number(text)`; None for a form this does not read exactly (a hexadecimal past 2^53).
pub(crate) fn js_number(s: &str) -> Option<f64> {
    let t = js_trim(s);
    if t.is_empty() {
        return Some(0.0);
    }
    let lower = t.to_ascii_lowercase();
    for (prefix, radix) in [("0x", 16u32), ("0o", 8), ("0b", 2)] {
        if let Some(digits) = lower.strip_prefix(prefix) {
            if digits.is_empty() || !digits.chars().all(|c| c.is_digit(radix)) {
                return Some(f64::NAN);
            }
            return match u64::from_str_radix(digits, radix) {
                Ok(n) if n <= 1 << 53 => Some(n as f64),
                _ => odd(),
            };
        }
    }
    let (negative, body) = match t.strip_prefix('-') {
        Some(rest) => (true, rest),
        None => (false, t.strip_prefix('+').unwrap_or(t)),
    };
    if body == "Infinity" {
        return Some(if negative {
            f64::NEG_INFINITY
        } else {
            f64::INFINITY
        });
    }
    if !valid_decimal(body) {
        return Some(f64::NAN);
    }
    let value: f64 = body.parse().ok()?;
    Some(if negative { -value } else { value })
}

/// `String(n)` of a double; None past the range where this prints as JavaScript does.
pub(crate) fn js_f64_string(f: f64) -> Option<String> {
    if f.is_nan() {
        return Some("NaN".into());
    }
    if f == 0.0 {
        return Some("0".into());
    }
    if f.is_infinite() {
        return Some(if f > 0.0 { "Infinity" } else { "-Infinity" }.into());
    }
    if f.abs() >= 1e21 || f.abs() < 1e-6 {
        return odd();
    }
    Some(format!("{f}"))
}

/// `String(n)` of a JSON number.
pub(crate) fn js_num_string(n: &Number) -> Option<String> {
    const SAFE: i64 = 1 << 53;
    if let Some(i) = n.as_i64() {
        return if i.abs() <= SAFE {
            Some(i.to_string())
        } else {
            odd()
        };
    }
    if let Some(u) = n.as_u64() {
        return if u <= SAFE as u64 {
            Some(u.to_string())
        } else {
            odd()
        };
    }
    js_f64_string(n.as_f64()?)
}

/// JavaScript truthiness.
pub(crate) fn truthy(v: &Value) -> bool {
    match v {
        Value::Null => false,
        Value::Bool(b) => *b,
        Value::Number(n) => n.as_f64().is_some_and(|f| f != 0.0 && !f.is_nan()),
        Value::String(s) => !s.is_empty(),
        Value::Array(_) | Value::Object(_) => true,
    }
}

/// `Number(v)`; None for an array or an object.
pub(crate) fn to_number(v: &Value) -> Option<f64> {
    match v {
        Value::Null => Some(0.0),
        Value::Bool(b) => Some(if *b { 1.0 } else { 0.0 }),
        Value::Number(n) => n.as_f64(),
        Value::String(s) => js_number(s),
        Value::Array(_) | Value::Object(_) => odd(),
    }
}

/// `String(v || "")`: the text of a truthy value, None inside Some for a falsy one.
pub(crate) fn truthy_text(v: &Value) -> Option<Option<String>> {
    match v {
        Value::String(s) if !s.is_empty() => Some(Some(s.clone())),
        Value::Number(n) if truthy(v) => Some(Some(js_num_string(n)?)),
        Value::Bool(true) => Some(Some("true".into())),
        Value::Null | Value::Bool(false) | Value::String(_) | Value::Number(_) => Some(None),
        Value::Array(_) | Value::Object(_) => odd(),
    }
}

/// A text field: null is None, a string is itself, anything else is not what TMDB sends.
pub(crate) fn text(v: &Value) -> Option<Option<&str>> {
    match v {
        Value::Null => Some(None),
        Value::String(s) => Some(Some(s)),
        _ => odd(),
    }
}

/// `v || null` of a text field: an empty string is none.
pub(crate) fn text_or_none(v: &Value) -> Option<Option<&str>> {
    Some(text(v)?.filter(|s| !s.is_empty()))
}

/// `list || []` where a list is expected.
pub(crate) fn list(v: &Value) -> Option<&[Value]> {
    match v {
        Value::Null => Some(&[]),
        Value::Array(a) => Some(a),
        _ => odd(),
    }
}

/// The first four UTF-16 units of a text (`slice(0, 4)`); None when that cuts a character.
pub(crate) fn first_four_units(s: &str) -> Option<String> {
    let mut out = String::new();
    let mut units = 0;
    for c in s.chars() {
        let width = c.len_utf16();
        if units + width > 4 {
            if units < 4 {
                return odd();
            }
            break;
        }
        out.push(c);
        units += width;
        if units == 4 {
            break;
        }
    }
    Some(out)
}

// ── group keys ─────────────────────────────────────────────────────────────────

const SEP: &str = r"(?:^|[\s\-–:|,.(])\s*";
const CURRENT: &str = "cur+ent|onwards";

/// seasonParts.ts RANGE_RE, SINGLE_RE and SHORT_RE.
fn marker_patterns() -> [String; 3] {
    [
        format!(
            r"{SEP}seasons?\s*0*(\d{{1,3}})\s*(?:-|–|to|&|and|,)\s*(?:s(?:eason)?\s*)?0*(\d{{1,3}}|{CURRENT})\b.*$"
        ),
        format!(r"{SEP}season\s*0*(\d{{1,3}})\b\s*(?:(?:to|-|–|&)?\s*({CURRENT})|\+)?\s*[).]?\s*$"),
        format!(
            r"{SEP}s0*(\d{{1,2}})(?:\s*(?:&|and|-|–|to)\s*(?:s?0*(\d{{1,2}})|({CURRENT})))?\s*[).]?\s*$"
        ),
    ]
}

static MARKERS: LazyLock<[Regex; 3]> =
    LazyLock::new(|| marker_patterns().map(|js| compile(&js, false)));
/// The same, case-insensitive (`new RegExp(re.source, "i")` of withoutSeasonMarker).
static MARKERS_ANY_CASE: LazyLock<[Regex; 3]> =
    LazyLock::new(|| marker_patterns().map(|js| compile(&js, true)));
/// seasonParts.ts TRAILING_YEAR.
static MARKER_YEAR: LazyLock<Regex> =
    LazyLock::new(|| compile(r"\s+[(\[]?(?:19|20)\d{2}[)\]]?$", false));
static MARKER_EDGE: LazyLock<Regex> = LazyLock::new(|| compile(r"[\s\-–:|,.(]+$", false));
/// metaEnrichment.ts TRAILING_YEAR.
static KEY_YEAR: LazyLock<Regex> =
    LazyLock::new(|| compile(r"[\s_\-]*[(\[]?(?:19|20)\d{2}[)\]]?\s*$", false));

/// seasonParts.ts seasonMarkerOf's `base`: the show's key without a season marker; None when the
/// name has none. `name` passes `exact`.
pub(crate) fn season_base(rules: &Rules, name: &str) -> Option<String> {
    let key = rules.normalize_title_key(name);
    let key = MARKER_YEAR.replacen(&key, 1, "").into_owned();
    let found = MARKERS.iter().find_map(|re| re.find(&key))?;
    let base = MARKER_EDGE.replacen(&key[..found.start()], 1, "");
    let base = js_trim(&base);
    // The whole name is "Season 2": nothing to call the show.
    (!base.is_empty()).then(|| base.to_string())
}

/// seasonParts.ts withoutSeasonMarker: "Lost: Season 2" -> "Lost". `name` passes `exact`.
fn without_season_marker(name: &str) -> String {
    let text = MARKER_YEAR.replacen(name, 1, "").into_owned();
    for re in MARKERS_ANY_CASE.iter() {
        let Some(found) = re.find(&text) else {
            continue;
        };
        let base = MARKER_EDGE.replacen(&text[..found.start()], 1, "");
        let base = js_trim(&base);
        let shown = if base.is_empty() { name } else { base };
        return shown.to_string();
    }
    name.to_string()
}

/// metaEnrichment.ts foldKeyPunctuation: a key's name without the punctuation copies of one title
/// spell differently.
pub fn fold_key_punctuation(key: &str) -> String {
    let kept: String = key
        .chars()
        .filter(|c| {
            !matches!(
                c,
                '\'' | '\u{2019}'
                    | '\u{2018}'
                    | '`'
                    | '\u{b4}'
                    | '\u{fffd}'
                    | '!'
                    | '?'
                    | '.'
                    | ','
            )
        })
        .collect();
    let is_dash = |c: char| matches!(c, '-' | '\u{2010}'..='\u{2015}' | '\u{2212}');
    let mut dashed = String::with_capacity(kept.len());
    let mut in_dash = false;
    for c in kept.chars() {
        if is_dash(c) {
            if !in_dash {
                dashed.push(' ');
            }
            in_dash = true;
        } else {
            dashed.push(c);
            in_dash = false;
        }
    }
    let mut spaced = String::with_capacity(dashed.len());
    let mut in_space = false;
    for c in dashed.chars() {
        if is_space(c) {
            if !in_space {
                spaced.push(' ');
            }
            in_space = true;
        } else {
            spaced.push(c);
            in_space = false;
        }
    }
    let folded = js_trim(&spaced);
    let shown = if folded.is_empty() { key } else { folded };
    shown.to_string()
}

/// What a group key is made of (metaEnrichment.ts naturalGroupKeyFor's arguments).
#[derive(Clone, Copy, Debug)]
pub struct KeyInput<'a> {
    /// "movie" or "series".
    pub kind: &'a str,
    pub name: &'a str,
    /// The year as stored; None or "" for none.
    pub year: Option<&'a str>,
    /// The TMDB id; None or 0 for none.
    pub tmdb_id: Option<i64>,
    /// The provider's category id.
    pub category: Option<&'a str>,
}

/// naturalGroupKeyFor: the group a title has by its own name, year and match, before any merge by
/// the admin. None: left to Node.
pub fn natural_group_key(rules: &Rules, input: &KeyInput) -> Option<String> {
    if !exact(input.name) {
        return why("non_ascii");
    }
    let KeyInput {
        kind, name, year, ..
    } = *input;
    // A series' season parts share their show's key (seasonParts.ts).
    let base = if kind == "series" {
        season_base(rules, name)
    } else {
        None
    };
    match input.tmdb_id.filter(|id| *id != 0) {
        None => {
            if let (Some(base), Some(category)) = (&base, input.category.filter(|c| !c.is_empty()))
            {
                return Some(format!(
                    "{kind}:{}:cat{category}",
                    fold_key_punctuation(base)
                ));
            }
            let key = fold_key_punctuation(&rules.normalize_title_key(name));
            Some(format!("{kind}:{key}:{}", year.unwrap_or("")))
        }
        Some(id) => {
            let key = fold_key_punctuation(&match base {
                Some(base) => base,
                None => rules.normalize_title_key(name),
            });
            let stripped = KEY_YEAR.replacen(&key, 1, "");
            let stripped = js_trim(&stripped);
            let no_year = if stripped.is_empty() {
                key.as_str()
            } else {
                stripped
            };
            Some(format!("{kind}:{no_year}:tmdb{id}"))
        }
    }
}

/// titleMerges.ts mergedKey over the resolved merges.
pub fn merged_key(merges: &HashMap<String, String>, key: String) -> String {
    merges.get(&key).cloned().unwrap_or(key)
}

/// groupKeyFor: the group key after the admin's merges.
pub fn group_key(
    rules: &Rules,
    merges: &HashMap<String, String>,
    input: &KeyInput,
) -> Option<String> {
    Some(merged_key(merges, natural_group_key(rules, input)?))
}

/// titleMerges.ts resolveMerges: follows chains (A into B, B into C: A into C).
pub fn resolve_merges(list: &[(String, String)]) -> HashMap<String, String> {
    let next: HashMap<&str, &str> = list
        .iter()
        .map(|(from, to)| (from.as_str(), to.as_str()))
        .collect();
    let mut out = HashMap::new();
    for (&from, &first) in &next {
        let mut to = first;
        let mut seen: HashSet<&str> = HashSet::from([from]);
        while let Some(&onward) = next.get(to) {
            if seen.contains(to) {
                break;
            }
            seen.insert(to);
            to = onward;
        }
        out.insert(from.to_string(), to.to_string());
    }
    out
}

/// displayNameOf: the cleaned name shown for a title; a series' season marker is left out.
pub fn display_name_of(rules: &Rules, kind: &str, name: &str) -> Option<String> {
    if !exact(name) {
        return why("non_ascii");
    }
    let cleaned = rules.strip_release_noise(name);
    Some(if kind == "series" {
        without_season_marker(&cleaned)
    } else {
        cleaned
    })
}

// ── what to search for ─────────────────────────────────────────────────────────

/// tmdb.ts TitleQuery.
#[derive(Clone, Debug, PartialEq)]
pub struct TitleQuery {
    pub query: String,
    pub year: Option<String>,
    /// Only accept a result whose name equals the query.
    pub strict: bool,
}

/// SEASON_PREFIX_RE.
static SEASON_PREFIX: LazyLock<Regex> =
    LazyLock::new(|| compile(r"^\s*season\s*\d+\s*[.:\-–]\s*", true));
/// TRAILING_YEAR_RE.
static TRAILING_YEAR: LazyLock<Regex> =
    LazyLock::new(|| compile(r"\s*[(\[]?((?:19|20)\d{2})[)\]]?\s*$", false));
/// titleYearOf's pattern.
static TITLE_YEAR: LazyLock<Regex> =
    LazyLock::new(|| compile(r"(?:^|[\s_\-(\[])((?:19|20)\d{2})[)\]]?\s*$", false));

fn is_word(c: char) -> bool {
    c.is_ascii_alphanumeric() || c == '_'
}

/// `text.replace(SEASON_SUFFIX_RE, "")`, the pattern
/// `\s*[:\-–|]?\s*\bseasons?(?=[\s:\d]|$)\s*:?\s*(?=.*\d).*$` (case-insensitive): from the first
/// "season" that is not inside a word, is followed by a space, a colon, a digit or the end, and
/// has a digit after it on a line of its own to the end, back over the spaces and one separator.
fn without_season_suffix(text: &str) -> String {
    let lower = text.to_ascii_lowercase();
    let mut from = 0;
    while let Some(found) = lower[from..].find("season") {
        let at = from + found;
        from = at + 1;
        if text[..at].chars().next_back().is_some_and(is_word) {
            continue;
        }
        let mut end = at + "season".len();
        if lower[end..].starts_with('s') {
            end += 1;
        }
        let next = text[end..].chars().next();
        if !next.is_none_or(|c| is_space(c) || c == ':' || c.is_ascii_digit()) {
            continue;
        }
        let mut rest = text[end..].trim_start_matches(is_space);
        if let Some(after) = rest.strip_prefix(':') {
            rest = after.trim_start_matches(is_space);
        }
        if rest.chars().any(is_line_end) || !rest.bytes().any(|b| b.is_ascii_digit()) {
            continue;
        }
        let mut start = at;
        while let Some(c) = text[..start].chars().next_back() {
            if !is_space(c) {
                break;
            }
            start -= c.len_utf8();
        }
        if let Some(c) = text[..start].chars().next_back()
            && matches!(c, ':' | '-' | '\u{2013}' | '|')
        {
            start -= c.len_utf8();
            while let Some(c) = text[..start].chars().next_back() {
                if !is_space(c) {
                    break;
                }
                start -= c.len_utf8();
            }
        }
        return text[..start].to_string();
    }
    text.to_string()
}

/// `text.split(/\s*[:|]\s*|\s+[\-–]\s+/)[0]`.
fn head_of(text: &str) -> &str {
    let chars: Vec<(usize, char)> = text.char_indices().collect();
    let mut i = 0;
    while i < chars.len() {
        let (at, c) = chars[i];
        if is_space(c) {
            let mut j = i;
            while j < chars.len() && is_space(chars[j].1) {
                j += 1;
            }
            if j < chars.len() {
                let after = chars[j].1;
                let spaced_dash = matches!(after, '-' | '\u{2013}')
                    && chars.get(j + 1).is_some_and(|n| is_space(n.1));
                if matches!(after, ':' | '|') || spaced_dash {
                    return &text[..at];
                }
            }
            i = j;
            continue;
        }
        if matches!(c, ':' | '|') {
            return &text[..at];
        }
        i += 1;
    }
    text
}

fn collapse_spaces(s: &str) -> String {
    let mut out = String::with_capacity(s.len());
    let mut in_space = false;
    for c in s.chars() {
        if is_space(c) {
            if !in_space {
                out.push(' ');
            }
            in_space = true;
        } else {
            out.push(c);
            in_space = false;
        }
    }
    out
}

/// The `push` of tmdbQueries.
fn push_query(
    out: &mut Vec<TitleQuery>,
    seen: &mut HashSet<String>,
    query: &str,
    year: Option<&str>,
    strict: bool,
) {
    let collapsed = collapse_spaces(query);
    let t = js_trim(&collapsed)
        .trim_matches(|c: char| is_space(c) || matches!(c, '-' | ':' | '|' | ','));
    let key = format!("{}|{}", t.to_lowercase(), year.unwrap_or(""));
    if len16(t) >= 2 && seen.insert(key) {
        out.push(TitleQuery {
            query: t.to_string(),
            year: year.map(String::from),
            strict,
        });
    }
}

/// tmdb.ts tmdbQueries: a short list of queries for a name, most specific first.
pub fn tmdb_queries(rules: &Rules, name: &str, year: Option<&str>) -> Option<Vec<TitleQuery>> {
    if !exact(name) {
        return why("non_ascii");
    }
    let year = year.filter(|y| !y.is_empty());
    let mut out = Vec::new();
    let mut seen = HashSet::new();
    let cleaned = rules.strip_release_noise(name);
    let base = SEASON_PREFIX.replacen(&cleaned, 1, "").into_owned();
    push_query(&mut out, &mut seen, &base, year, false);
    if year.is_some() {
        push_query(&mut out, &mut seen, &base, None, false);
    }
    let no_season = without_season_suffix(&base);
    let no_season = js_trim(&no_season);
    if !no_season.is_empty() && no_season != base {
        push_query(&mut out, &mut seen, no_season, year, false);
        push_query(&mut out, &mut seen, no_season, None, false);
    }
    if let Some(trailing) = TRAILING_YEAR.captures(no_season)
        && let (Some(whole), Some(digits)) = (trailing.get(0), trailing.get(1))
        && whole.start() > 0
    {
        let t = js_trim(&no_season[..whole.start()]);
        // Strict: "Blade Runner 2049" must never fall back to a guess at "Blade Runner".
        if !t.is_empty() {
            push_query(&mut out, &mut seen, t, Some(digits.as_str()), true);
            push_query(&mut out, &mut seen, t, None, true);
        }
    }
    let without_year = TRAILING_YEAR.replacen(no_season, 1, "");
    let head = js_trim(head_of(&without_year));
    if len16(head) >= 3 && head.to_lowercase() != no_season.to_lowercase() {
        push_query(&mut out, &mut seen, head, None, true);
    }
    Some(out)
}

/// tmdb.ts titleYearOf: the year a portal wrote at the end of a name, after release noise is
/// removed. Outer None: left to Node.
pub fn title_year_of(rules: &Rules, name: &str) -> Option<Option<i64>> {
    if !exact(name) {
        return why("non_ascii");
    }
    let cleaned = rules.strip_release_noise(name);
    Some(
        TITLE_YEAR
            .captures(&cleaned)
            .and_then(|c| c.get(1)?.as_str().parse().ok()),
    )
}

// ── choosing a result ──────────────────────────────────────────────────────────

static NOT_NAME: LazyLock<Regex> =
    LazyLock::new(|| Regex::new(r"[^\p{L}\p{N}]+").expect("name pattern"));

/// tmdb.ts normName: lower case, every run of other characters one space.
pub fn norm_name(s: &str) -> String {
    let lower = s.to_lowercase();
    let spaced = NOT_NAME.replace_all(&lower, " ");
    js_trim(&spaced).to_string()
}

/// tmdb.ts similarity: 1 - edit distance / longer length (over UTF-16 units).
pub fn similarity(a: &str, b: &str) -> f64 {
    if a == b {
        return 1.0;
    }
    let a: Vec<u16> = a.encode_utf16().collect();
    let b: Vec<u16> = b.encode_utf16().collect();
    let (m, n) = (a.len(), b.len());
    if m == 0 || n == 0 {
        return 0.0;
    }
    let mut prev: Vec<usize> = (0..=n).collect();
    for (i, &ca) in a.iter().enumerate() {
        let mut cur = vec![i + 1];
        for (j, &cb) in b.iter().enumerate() {
            let same = usize::from(ca != cb);
            let best = (prev[j + 1] + 1).min(cur[j] + 1).min(prev[j] + same);
            cur.push(best);
        }
        prev = cur;
    }
    1.0 - prev[n] as f64 / m.max(n) as f64
}

/// tmdb.ts oneWordFits: a one-word name is only one of a result's names when it is nearly that
/// name or opens a two-word one.
pub fn one_word_fits(want: &str, names: &[String]) -> bool {
    if want.is_empty() || want.contains(' ') {
        return true;
    }
    names.iter().any(|n| {
        let words: Vec<&str> = n.split(' ').collect();
        (words.len() == 2 && words[0] == want) || (words.len() == 1 && similarity(want, n) >= 0.8)
    })
}

/// `String(date || "").slice(0, 4)`.
fn year_text(date: &Value) -> Option<String> {
    first_four_units(&truthy_text(date)?.unwrap_or_default())
}

/// tmdb.ts pickResult: the index of the result that best fits the query (name match first, then
/// year, then popularity); the inner None is "none fits". Outer None: left to Node.
pub fn pick_result(
    results: &[Value],
    q: &TitleQuery,
    movie: bool,
    title_year: Option<i64>,
    full_title: Option<&str>,
) -> Option<Option<usize>> {
    let full = full_title.filter(|t| !t.is_empty()).map(norm_name);
    let want = norm_name(&q.query);
    let mut best = None;
    let mut best_score = f64::NEG_INFINITY;
    for (index, r) in results.iter().take(10).enumerate() {
        if !r.is_object() {
            return odd();
        }
        let mut names = Vec::new();
        for key in ["title", "name", "original_title", "original_name"] {
            if let Some(t) = truthy_text(get(r, key))? {
                names.push(norm_name(&t));
            }
        }
        let exact_hit = names.contains(&want);
        let starts = !exact_hit
            && names
                .iter()
                .any(|n| n.starts_with(&format!("{want} ")) || want.starts_with(&format!("{n} ")));
        if q.strict && !exact_hit {
            continue;
        }
        if !exact_hit && !one_word_fits(&want, &names) {
            continue;
        }
        let ry = year_text(get(
            r,
            if movie {
                "release_date"
            } else {
                "first_air_date"
            },
        ))?;
        // TMDB's title equal to our whole title (a number included) is trusted as it is.
        let same_title = full.as_ref().is_some_and(|f| names.contains(f));
        if let Some(ty) = title_year.filter(|t| *t != 0)
            && !same_title
            && (ry.is_empty() || (js_number(&ry)? - ty as f64).abs() > 1.0)
        {
            continue;
        }
        let mut score = if exact_hit {
            100.0
        } else if starts {
            60.0
        } else {
            20.0
        };
        if let Some(qy) = q.year.as_deref().filter(|y| !y.is_empty())
            && !ry.is_empty()
        {
            let d = (js_number(qy)? - js_number(&ry)?).abs();
            score += if d == 0.0 {
                30.0
            } else if d == 1.0 {
                15.0
            } else if d <= 3.0 {
                5.0
            } else {
                -10.0
            };
        }
        let popularity = to_number(get(r, "popularity"))?;
        let popularity = if popularity.is_nan() { 0.0 } else { popularity };
        score += (popularity / 10.0).min(10.0);
        if score > best_score {
            best_score = score;
            best = Some(index);
        }
    }
    Some(best)
}

/// JavaScript's encodeURIComponent.
pub fn encode_uri_component(s: &str) -> String {
    let mut out = String::with_capacity(s.len());
    for b in s.bytes() {
        if b.is_ascii_alphanumeric() || b"-_.!~*'()".contains(&b) {
            out.push(b as char);
        } else {
            out.push_str(&format!("%{b:02X}"));
        }
    }
    out
}

/// The path of tmdb.ts search(): `/search/{kind}?query=...&language=en-US{&year=...}`.
pub fn search_path(movie: bool, query: &str, year: Option<&str>) -> String {
    let kind = if movie { "movie" } else { "tv" };
    let year = match year.filter(|y| !y.is_empty()) {
        None => String::new(),
        Some(y) if movie => format!("&year={y}"),
        Some(y) => format!("&first_air_date_year={y}"),
    };
    format!(
        "/search/{kind}?query={}&language=en-US{year}",
        encode_uri_component(query)
    )
}

/// The searching half of tmdb.ts fetchMeta: each query of the name in turn, `search` giving the
/// results TMDB lists for a path (none: an empty list), until one is chosen. Gives the chosen
/// result; the inner None is "TMDB has nothing for it". Outer None: left to Node.
pub fn choose(
    rules: &Rules,
    movie: bool,
    name: &str,
    year: Option<&str>,
    mut search: impl FnMut(&str) -> Vec<Value>,
) -> Option<Option<Value>> {
    let title_year = title_year_of(rules, name)?;
    let cleaned = rules.strip_release_noise(name);
    for q in tmdb_queries(rules, name, year)? {
        let path = search_path(movie, &q.query, q.year.as_deref());
        let results = search(&path);
        if let Some(index) = pick_result(&results, &q, movie, title_year, Some(&cleaned))? {
            return Some(results.get(index).cloned());
        }
    }
    Some(None)
}

/// metaEnrichment.ts extractYear: the first year 1900-2099 standing on its own in a text.
pub fn extract_year(text: &str) -> String {
    static YEAR: LazyLock<Regex> = LazyLock::new(|| compile(r"\b(?:19|20)\d{2}\b", false));
    YEAR.find(text)
        .map(|m| m.as_str().to_string())
        .unwrap_or_default()
}

/// metaEnrichment.ts splitList: a comma-separated text as its trimmed, non-empty parts.
pub fn split_list(raw: &str) -> Vec<String> {
    raw.split(',')
        .map(js_trim)
        .filter(|s| !s.is_empty())
        .map(String::from)
        .collect()
}

/// metaEnrichment.ts portalPlot: the portal's own plot, when it is a real sentence. Outer None:
/// left to Node.
pub fn portal_plot(item: &Value) -> Option<Option<String>> {
    let first = get(item, "plot");
    let picked = if first.is_null() {
        get(item, "description")
    } else {
        first
    };
    let p = js_trim(text(picked)?.unwrap_or("")).to_string();
    Some((!p.is_empty() && p != "-" && p.to_lowercase() != "no description available").then_some(p))
}

#[cfg(test)]
pub(crate) fn recorded() -> Value {
    let mut all = serde_json::Map::new();
    for file in ["match-rules", "match-picks", "match-imdb", "match-meta"] {
        let text = std::fs::read_to_string(format!(
            "{}/rust/tests/cases/{file}.json",
            env!("CARGO_MANIFEST_DIR")
        ))
        .expect("recorded cases (npx tsx rust/tests/cases/gen-match-rules.ts)");
        let part: Value = serde_json::from_str(&text).expect("cases JSON");
        all.extend(part.as_object().expect("an object").clone());
    }
    Value::Object(all)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn s(v: &Value) -> &str {
        v.as_str().expect("a string")
    }

    fn opt(v: &Value) -> Option<&str> {
        v.as_str()
    }

    #[test]
    fn group_keys_are_made_as_node_makes_them() {
        let all = recorded();
        let rules = Rules::new(None);
        let (mut answered, mut left) = (0, 0);
        for set in all["groups"].as_array().expect("groups") {
            let list: Vec<(String, String)> = set["merges"]
                .as_array()
                .expect("merges")
                .iter()
                .map(|m| (s(&m[0]).to_string(), s(&m[1]).to_string()))
                .collect();
            let merges = resolve_merges(&list);
            let recorded_merges = set["resolved"].as_object().expect("resolved");
            assert_eq!(merges.len(), recorded_merges.len());
            for (from, to) in recorded_merges {
                assert_eq!(merges.get(from).map(String::as_str), to.as_str(), "{from}");
            }
            for case in set["cases"].as_array().expect("cases") {
                let input = KeyInput {
                    kind: s(&case[0]),
                    name: s(&case[1]),
                    year: opt(&case[2]),
                    tmdb_id: case[3].as_i64(),
                    category: opt(&case[4]),
                };
                let label = format!("{input:?}");
                let natural = natural_group_key(&rules, &input);
                let shown = display_name_of(&rules, input.kind, input.name);
                let key = group_key(&rules, &merges, &input);
                if !exact(input.name) {
                    assert!(
                        natural.is_none() && key.is_none() && shown.is_none(),
                        "{label}"
                    );
                    left += 1;
                    continue;
                }
                assert_eq!(natural.as_deref(), Some(s(&case[5])), "{label}");
                assert_eq!(key.as_deref(), Some(s(&case[6])), "{label}");
                assert_eq!(shown.as_deref(), Some(s(&case[7])), "{label}");
                answered += 1;
            }
        }
        assert!(answered > 500, "only {answered} keys checked");
        assert!(left < 20, "{left} left to Node");
    }

    #[test]
    fn punctuation_is_folded_as_node_folds_it() {
        let all = recorded();
        let cases = all["folds"].as_array().expect("folds");
        for case in cases {
            assert_eq!(
                fold_key_punctuation(s(&case[0])),
                s(&case[1]),
                "{:?}",
                case[0]
            );
        }
        assert!(cases.len() > 100, "only {} folds", cases.len());
    }

    #[test]
    fn searches_are_made_as_node_makes_them() {
        let all = recorded();
        let rules = Rules::new(None);
        let (mut answered, mut left) = (0, 0);
        for case in all["queries"].as_array().expect("queries") {
            let (name, year) = (s(&case[0]), opt(&case[1]));
            let queries = tmdb_queries(&rules, name, year);
            let title_year = title_year_of(&rules, name);
            if !exact(name) {
                assert!(queries.is_none() && title_year.is_none(), "{name:?}");
                left += 1;
                continue;
            }
            let want: Vec<TitleQuery> = case[2]
                .as_array()
                .expect("queries")
                .iter()
                .map(|q| TitleQuery {
                    query: s(&q["query"]).to_string(),
                    year: opt(&q["year"]).map(String::from),
                    strict: q["strict"].as_bool().expect("strict"),
                })
                .collect();
            assert_eq!(queries, Some(want), "{name:?} {year:?}");
            assert_eq!(title_year, Some(case[3].as_i64()), "{name:?}");
            answered += 1;
        }
        assert!(answered > 300, "only {answered} names checked");
        assert!(left < 20, "{left} left to Node");
    }

    #[test]
    fn results_are_chosen_as_node_chooses_them() {
        let all = recorded();
        let (mut answered, mut left) = (0, 0);
        for case in all["picks"].as_array().expect("picks") {
            let results = case["results"].as_array().expect("results");
            let q = TitleQuery {
                query: s(&case["query"]["query"]).to_string(),
                year: opt(&case["query"]["year"]).map(String::from),
                strict: case["query"]["strict"].as_bool().expect("strict"),
            };
            let movie = case["movie"].as_bool().expect("movie");
            let got = pick_result(
                results,
                &q,
                movie,
                case["titleYear"].as_i64(),
                opt(&case["fullTitle"]),
            );
            if case["threw"].as_bool() == Some(true) {
                assert!(got.is_none(), "Node threw: {case}");
                left += 1;
                continue;
            }
            match got {
                None => left += 1,
                Some(index) => {
                    assert_eq!(index.map(|i| i as i64), case["picked"].as_i64(), "{case}");
                    answered += 1;
                }
            }
        }
        assert!(answered > 100, "only {answered} choices checked");
        assert!(left < 60, "{left} left to Node");
    }

    #[test]
    fn a_name_is_searched_until_a_result_is_chosen() {
        let all = recorded();
        let rules = Rules::new(None);
        let (mut answered, mut left) = (0, 0);
        for case in all["fetches"].as_array().expect("fetches") {
            let movie = case["movie"].as_bool().expect("movie");
            let answers = case["answers"].as_object().expect("answers");
            let mut asked = Vec::new();
            let got = choose(
                &rules,
                movie,
                s(&case["name"]),
                opt(&case["year"]),
                |path| {
                    asked.push(path.to_string());
                    answers
                        .get(path)
                        .and_then(Value::as_array)
                        .cloned()
                        .unwrap_or_default()
                },
            );
            if case["threw"].as_bool() == Some(true) || !exact(s(&case["name"])) {
                assert!(got.is_none(), "{case}");
                left += 1;
                continue;
            }
            let Some(chosen) = got else {
                left += 1;
                continue;
            };
            let want: Vec<&str> = case["asked"]
                .as_array()
                .expect("asked")
                .iter()
                .map(s)
                .collect();
            assert_eq!(asked, want, "{}", case["name"]);
            assert_eq!(
                chosen.as_ref().and_then(|r| r["id"].as_i64()),
                case["id"].as_i64(),
                "{}",
                case["name"]
            );
            answered += 1;
        }
        assert!(answered > 60, "only {answered} searches checked");
        assert!(left < 30, "{left} left to Node");
    }

    #[test]
    fn small_helpers_read_as_node_reads() {
        let all = recorded();
        for case in all["years"].as_array().expect("years") {
            assert_eq!(extract_year(s(&case[0])), s(&case[1]), "{:?}", case[0]);
        }
        for case in all["lists"].as_array().expect("lists") {
            let want: Vec<&str> = case[1].as_array().expect("list").iter().map(s).collect();
            assert_eq!(split_list(s(&case[0])), want, "{:?}", case[0]);
        }
        for case in all["plots"].as_array().expect("plots") {
            assert_eq!(
                portal_plot(&case[0]).expect("a string plot"),
                opt(&case[1]).map(String::from),
                "{}",
                case[0]
            );
        }
        for case in all["numbers"].as_array().expect("numbers") {
            let got = js_number(s(&case[0])).expect("a plain number");
            // JSON cannot hold NaN (null here) or the infinities (written as text).
            let want = match &case[1] {
                Value::String(t) if t == "Infinity" => f64::INFINITY,
                Value::String(t) if t == "-Infinity" => f64::NEG_INFINITY,
                v => v.as_f64().unwrap_or(f64::NAN),
            };
            if want.is_nan() {
                assert!(got.is_nan(), "number {:?}", case[0]);
            } else {
                assert_eq!(got.to_bits(), want.to_bits(), "number {:?}", case[0]);
            }
        }
        for case in all["uris"].as_array().expect("uris") {
            assert_eq!(
                encode_uri_component(s(&case[0])),
                s(&case[1]),
                "{:?}",
                case[0]
            );
        }
    }

    /// A file from a private comparison (MATCH_RULES_PRIVATE): one JSON array per line, made by a
    /// script that runs Node's functions over names from a real catalog. Skipped without it.
    #[test]
    fn a_private_file_of_names_gives_the_same_keys() {
        let Ok(path) = std::env::var("MATCH_RULES_PRIVATE") else {
            eprintln!("MATCH_RULES_PRIVATE not set: the private comparison is skipped");
            return;
        };
        let text = std::fs::read_to_string(&path).expect("the private file");
        let rules = Rules::new(None);
        let (mut checked, mut left, mut different) = (0u64, 0u64, 0u64);
        for line in text.lines().filter(|l| !l.is_empty()) {
            let case: Value = serde_json::from_str(line).expect("a line of JSON");
            let input = KeyInput {
                kind: s(&case[0]),
                name: s(&case[1]),
                year: opt(&case[2]),
                tmdb_id: case[3].as_i64(),
                category: opt(&case[4]),
            };
            if !exact(input.name) {
                left += 1;
                continue;
            }
            let natural = natural_group_key(&rules, &input);
            let shown = display_name_of(&rules, input.kind, input.name);
            let queries = tmdb_queries(&rules, input.name, input.year);
            let title_year = title_year_of(&rules, input.name);
            let want: Vec<TitleQuery> = case[7]
                .as_array()
                .expect("queries")
                .iter()
                .map(|q| TitleQuery {
                    query: s(&q["query"]).to_string(),
                    year: opt(&q["year"]).map(String::from),
                    strict: q["strict"].as_bool().expect("strict"),
                })
                .collect();
            let same = natural.as_deref() == opt(&case[5])
                && shown.as_deref() == opt(&case[6])
                && queries == Some(want)
                && title_year == Some(case[8].as_i64());
            if !same {
                different += 1;
            }
            checked += 1;
        }
        eprintln!(
            "private comparison: {checked} names checked, {left} left to Node, {different} different"
        );
        assert_eq!(
            different, 0,
            "{different} of {checked} names differ from Node"
        );
        assert!(checked > 0, "the private file is empty");
    }
}
