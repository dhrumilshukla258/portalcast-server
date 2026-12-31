//! Title cleaning as content/titleClean.ts and content/channelNames.ts do it, for the
//! `title_key` and `clean_name` every catalog item carries (routes/stalkerV2/shared.ts
//! withTitleKey).
//!
//! The patterns are built as Node builds them, as JavaScript pattern text (the alternations are
//! ordered by that text's length, which decides which alternative wins), then each is
//! translated to this regex engine: JavaScript's `\s` (its own set of spaces), `\b` (ASCII
//! words), `\d` (ASCII digits), `.` (anything but a line terminator) and, beyond ASCII, which
//! letters are the same in any case (`any_case`) spelled out. The word lists' changes (Admin, per
//! portal) come from Node in the answer stamp (`titleWords`), the changes title cleaning uses at
//! that moment.
//!
//! Two letters (U+017F, U+212A) this engine's case folding matches to an ASCII letter and
//! JavaScript's does not: the patterns get others in their place (`lend`).

use crate::settings::js_trim;
use regex::{Captures, Regex};
use serde_json::Value;
use std::borrow::Cow;
use std::collections::{HashMap, HashSet};
use std::sync::LazyLock;

/// JavaScript's `\s`.
const JS_S: &str = r"[\t\n\x0B\x0C\r \x{A0}\x{1680}\x{2000}-\x{200A}\x{2028}\x{2029}\x{202F}\x{205F}\x{3000}\x{FEFF}]";
/// JavaScript's `.` (no `s` flag).
const JS_DOT: &str = r"[^\n\r\x{2028}\x{2029}]";
/// titleClean.ts NEVER: an emptied list matches nothing.
const NEVER: &str = "(?!x)x";

pub const LANGUAGE_ALIASES: &[(&str, &[&str])] = &[
    (
        "Hindi",
        &[
            "hindi",
            "hin",
            "south dub",
            "south dubbed",
            "eng dub",
            "english dub",
        ],
    ),
    ("Tamil", &["tamil", "tam"]),
    ("Telugu", &["telugu", "tel"]),
    ("Malayalam", &["malayalam", "mal"]),
    ("Kannada", &["kannada", "kan", "kann"]),
    ("Bengali", &["bengali", "bangla", "ben", "bangali"]),
    ("Punjabi", &["punjabi", "pun"]),
    ("Marathi", &["marathi", "mar"]),
    ("Odia", &["odia", "oriya"]),
    ("Gujarati", &["gujarati", "gujrati", "guj"]),
    ("Assamese", &["assamese", "asm"]),
    ("Urdu", &["urdu"]),
    ("Bhojpuri", &["bhojpuri", "bhoj"]),
    ("Sindhi", &["sindhi"]),
    ("English", &["english", "eng", "en"]),
    ("French", &["french"]),
    ("Spanish", &["spanish", "es"]),
    ("German", &["german"]),
    ("Italian", &["italian"]),
    ("Portuguese", &["portuguese", "porteguese", "pt"]),
    ("Russian", &["russian"]),
    ("Arabic", &["arabic"]),
    ("Chinese", &["chinese"]),
    ("Japanese", &["japanese"]),
    ("Korean", &["korean"]),
];

pub const QUALITY_TAGS: &[&str] = &[
    r"Dual\s*Audio",
    "Dubbed",
    "Dubb?",
    "Multi",
    "TriAudio",
    "4K",
    "UHD",
    "FHD",
    "HD",
    "SD",
    "SDR",
    "HDR",
    "HDRip",
    "HDTV",
    "HDCAM",
    "BluRay",
    "Blu-?Ray",
    "BRRip",
    "WEBRip",
    "WEB-?DL",
    "DVDRip",
    "DVD-?Rip",
    "CAM",
    "HDTS",
    "TS",
    "PDVD",
    "480p",
    "720p",
    "1080p",
    "2160p",
    "CC",
    "Natok",
    "Notok",
    r"Web\s*Series",
];

pub const CHANNEL_FAMILIES: &[(&str, &[&str])] = &[
    (
        "Colors",
        &[
            "Kannada", "Tamil", "Gujarati", "Bangla", "Marathi", "Odia", "Punjabi", "Rishtey",
            "Super", "Infinity",
        ],
    ),
    (
        "Zee",
        &[
            "TV",
            "Telugu",
            "Tamil",
            "Kannada",
            "Marathi",
            "Bangla",
            "Punjabi",
            "Malayalam",
            "Cafe",
            "Cinema",
            "News",
            "Anmol",
            "Bollywood",
            "Classic",
            "Action",
            "World",
        ],
    ),
    (
        "Star",
        &[
            "Plus", "Vijay", "Jalsha", "Pravah", "Suvarna", "Maa", "Bharat", "Utsav", "Gold",
            "World", "Movies", "Sports",
        ],
    ),
    (
        "Sony",
        &["TV", "SAB", "Liv", "Max", "Aath", "Rox", "Marathi"],
    ),
    ("Sun", &["TV", "Bangla", "Marathi", "Neo", "Life"]),
    ("Gemini", &["TV", "Music", "Movies"]),
    ("Maa", &["TV", "Gold", "Movies"]),
    ("ETV", &["Telugu", "Plus", "Andhra"]),
];

pub const CHANNEL_SINGLES: &[&str] = &[
    r"Life\s+OK",
    "Asianet",
    r"Vijay\s*TV",
    r"SAB\s*TV",
    "Rishtey",
    r"Big\s+Magic",
    r"Aaj\s+Tak",
    r"Republic\s*TV",
    "NDTV",
    "CNN",
    "BBC",
    "Discovery",
    r"National\s+Geographic",
    r"Nat\s+Geo",
    r"HUM\s*TV",
    r"ARY\s*Digital",
    r"Har\s*Pal\s*Geo",
    r"MUN\s*TV",
    r"Dangal\s*TV",
    r"And\s*TV",
    "MTV",
    r"Express\s*Tv",
    r"Urdu\s*Tv\s*Show",
    r"Urdu\s*1",
];

/// channelNames.ts CHANNELS: canonical name, then the spellings portals use (lowercase).
pub const CHANNELS: &[(&str, &[&str])] = &[
    ("HUM TV", &["hum tv drama", "hum tv", "hum"]),
    (
        "ARY Digital",
        &["ary digital drama", "ary digital", "ary digita", "ary"],
    ),
    ("ARY Zindagi", &["ary zindagi"]),
    (
        "Har Pal Geo",
        &["har pal geo", "harpal geo", "geo tv", "geo entertainment"],
    ),
    ("Geo Kahani", &["geo kahani"]),
    ("Express TV", &["express tv", "express entertainment"]),
    ("MUN TV", &["mun tv"]),
    (
        "Green TV",
        &["green tv entertainment", "green entertainment", "green tv"],
    ),
    ("TV One", &["tv one"]),
    (
        "A Plus",
        &[
            "a plus entertainment",
            "aplus entertainment",
            "aplus tv",
            "a plus",
        ],
    ),
    ("AAN TV", &["aan tv", "ann tv"]),
    ("PTV Home", &["ptv home"]),
    ("PTV", &["ptv"]),
    ("Hey TV", &["hey tv"]),
    ("Bol Entertainment", &["bol entertainment"]),
    ("SAB TV Pakistan", &["sab tv pakistan"]),
    ("Urdu 1", &["urdu 1", "urdu one"]),
    ("Urdu TV", &["urdu tv show", "urdu tv", "urdu show"]),
    (
        "Play Entertainment",
        &["play entertainment tv", "play entertainment", "play tv"],
    ),
    ("Aur Life", &["aur life"]),
    ("Aaj Entertainment", &["aaj entertainment"]),
    ("Star Plus", &["star plus"]),
    ("Star Bharat", &["star bharat"]),
    ("Star Maa", &["star maa telugu", "star maa"]),
    (
        "Star Vijay",
        &["star vijay tamil", "star vijay", "vijay tv"],
    ),
    ("Star Suvarna", &["star suvarna kannada", "star suvarna"]),
    ("Star Jalsha", &["star jalsha bangla", "star jalsha"]),
    ("Star World", &["star world"]),
    ("Star Pravah", &["star pravah marathi", "star pravah"]),
    ("Colors", &["colors tv", "colors"]),
    ("Colors Kannada", &["colors kannada"]),
    ("Colors Marathi", &["colors marathi"]),
    ("Colors Gujarati", &["colors gujarati", "colors gujrati"]),
    ("Colors Tamil", &["colors tv tamil", "colors tamil"]),
    ("Colors Bangla", &["colors bangla", "colors bengali"]),
    ("Zee TV", &["zee tv"]),
    ("Zee Zindagi", &["zee zindagi"]),
    ("Zee Anmol", &["zee anmol"]),
    ("Zee Zest", &["zee zest"]),
    ("Zing", &["zing"]),
    ("Big Magic", &["big magic"]),
    ("Zee Tamil", &["zee tamil"]),
    ("Zee Telugu", &["zee telugu"]),
    ("Zee Kannada", &["zee kannada"]),
    ("Zee Marathi", &["zee marathi"]),
    ("Zee Punjabi", &["zee punjabi"]),
    ("Zee Malayalam", &["zee malayalam", "zee keralam"]),
    ("Zee Bangla", &["zee bangla", "zee bengali"]),
    ("Zee5", &["zee5 originals", "zee5 marathi", "zee5", "zee 5"]),
    ("SonyLIV", &["sony liv", "sonyliv", "sony live"]),
    (
        "JioHotstar",
        &["jiohotstar", "hotstar", "jiocinema", "jio cinema"],
    ),
    ("Voot", &["voot tv", "voot"]),
    ("Aha", &["aha"]),
    ("Sun NXT", &["sun nxt"]),
    (
        "Sony TV",
        &[
            "sony tv",
            "set entertainment",
            "sony entertainment television",
            "sony",
        ],
    ),
    ("Sony SAB", &["sony sab", "sab tv"]),
    ("Sony Marathi", &["sony marathi"]),
    ("Sun TV", &["sun tv tamil", "sun tv"]),
    ("Sun Bangla", &["sun bangla"]),
    ("Sun Marathi", &["sun marathi"]),
    ("Sun Neo", &["sun neo tv", "sun neo"]),
    ("Gemini TV", &["gemini tv telugu", "gemini tv", "gemini"]),
    ("ETV Telugu", &["etv telugu", "etv"]),
    ("ETV Kannada", &["etv kannada"]),
    (
        "Asianet",
        &[
            "asianet malayalam",
            "asiannet malayalam",
            "asiannet",
            "asianet",
        ],
    ),
    ("Surya TV", &["surya tv malayalam", "surya tv"]),
    ("Flowers TV", &["flowers tv malayalam", "flowers tv"]),
    ("Mazhavil Manorama", &["mazhavil manorama", "manorama"]),
    ("Shemaroo TV", &["shemaroo tv marathi", "shemaroo tv"]),
    ("Saregama TV", &["saregama tv tamil", "saregama tv"]),
    ("Kalaignar TV", &["kalaignar tv tamil", "kalaignar tv"]),
    ("Udaya TV", &["udaya tv kannada", "udaya tv", "udaya"]),
    ("NXT", &["nxt"]),
    ("Dangal TV", &["dangal tv", "dangal"]),
    ("&TV", &["and tv", "&tv", "& tv"]),
    ("MTV", &["mtv"]),
];

/// One portal's changes to the word lists (titleClean.ts TitleWordEdits), as Node applied them.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct Edits {
    lang_add: Vec<(String, String)>,
    lang_remove: Vec<String>,
    tags_add: Vec<String>,
    tags_remove: Vec<String>,
    channels_add: Vec<String>,
    channels_remove: Vec<String>,
}

impl Edits {
    /// titleWords.ts wordsOf: every word they touch.
    pub fn words(&self) -> impl Iterator<Item = &str> {
        let spellings = self.lang_add.iter().map(|(spelling, _)| spelling);
        spellings
            .chain(&self.lang_remove)
            .chain(&self.tags_add)
            .chain(&self.tags_remove)
            .chain(&self.channels_add)
            .chain(&self.channels_remove)
            .map(String::as_str)
    }

    /// The stamp's `titleWords`: null is the defaults (Some(None)); None when it is not what
    /// Node writes there.
    pub fn from_stamp(value: &Value) -> Option<Option<Edits>> {
        if value.is_null() {
            return Some(None);
        }
        let obj = value.as_object()?;
        let list = |group: &str, key: &str| -> Option<Vec<String>> {
            match obj.get(group).and_then(|g| g.get(key)) {
                None | Some(Value::Null) => Some(Vec::new()),
                Some(v) => v
                    .as_array()?
                    .iter()
                    .map(|w| w.as_str().map(String::from))
                    .collect(),
            }
        };
        let lang_add = match obj.get("languages").and_then(|g| g.get("add")) {
            None | Some(Value::Null) => Vec::new(),
            Some(v) => v
                .as_array()?
                .iter()
                .map(|e| {
                    let s = e.get("spelling")?.as_str()?;
                    let l = e.get("language")?.as_str()?;
                    Some((s.to_string(), l.to_string()))
                })
                .collect::<Option<_>>()?,
        };
        Some(Some(Edits {
            lang_add,
            lang_remove: list("languages", "remove")?,
            tags_add: list("tags", "add")?,
            tags_remove: list("tags", "remove")?,
            channels_add: list("channels", "add")?,
            channels_remove: list("channels", "remove")?,
        }))
    }
}

/// A JavaScript string's length (UTF-16 code units).
fn js_len(s: &str) -> usize {
    s.encode_utf16().count()
}

fn is_js_space(c: char) -> bool {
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

/// `s.replace(/\s+/g, " ")`.
fn collapse_spaces(s: &str) -> String {
    let mut out = String::with_capacity(s.len());
    let mut in_space = false;
    for c in s.chars() {
        if is_js_space(c) {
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

/// The regex specials titleClean.ts escapes (`/[.*+?^${}()|[\]\\]/g`).
fn escape_js(s: &str) -> String {
    let mut out = String::with_capacity(s.len() + 4);
    for c in s.chars() {
        if ".*+?^${}()|[]\\".contains(c) {
            out.push('\\');
        }
        out.push(c);
    }
    out
}

/// titleClean.ts wordOf: a list entry as people write it.
pub fn word_of(fragment: &str) -> String {
    fragment
        .replace(r"\s*", " ")
        .replace(r"\s+", " ")
        .replace("-?", "-")
        .replace("b?", "")
        .to_lowercase()
}

/// titleClean.ts escapeWord.
fn escape_word(word: &str) -> String {
    let escaped = escape_js(js_trim(word));
    let mut out = String::with_capacity(escaped.len());
    let mut in_space = false;
    for c in escaped.chars() {
        if is_js_space(c) {
            if !in_space {
                out.push_str(r"\s+");
            }
            in_space = true;
        } else {
            out.push(c);
            in_space = false;
        }
    }
    out
}

/// titleClean.ts alt: longest pattern text first (a stable sort, as V8's), or NEVER.
fn alt(mut xs: Vec<String>) -> String {
    if xs.is_empty() {
        return NEVER.to_string();
    }
    xs.sort_by_key(|x| std::cmp::Reverse(js_len(x)));
    xs.join("|")
}

/// What JavaScript compares a letter beyond ASCII by where case is ignored without the `u` flag: its upper case,
/// or itself where that is several characters ("ß") or an ASCII letter ("ı").
fn js_canonical(c: char) -> char {
    if c > '\u{ffff}' {
        return c; // two units to JavaScript, neither of which has a case
    }
    let mut upper = c.to_uppercase();
    match (upper.next(), upper.next()) {
        (Some(u), None) if !u.is_ascii() && u <= '\u{ffff}' => u,
        _ => c,
    }
}

/// The letters beyond ASCII that JavaScript takes for one another in any case, by `js_canonical`; not those that
/// stand alone.
static SAME_LETTERS: LazyLock<HashMap<char, String>> = LazyLock::new(|| {
    let mut same: HashMap<char, String> = HashMap::new();
    for c in '\u{80}'..='\u{ffff}' {
        same.entry(js_canonical(c)).or_default().push(c);
    }
    same.retain(|_, letters| letters.chars().nth(1).is_some());
    same.shrink_to_fit();
    same
});

/// A character beyond ASCII of a pattern that ignores case, for this engine: its own case folding takes more letters
/// for one another ("ß" and "ẞ", "ω" and the ohm sign) than JavaScript's.
fn any_case(c: char) -> String {
    match SAME_LETTERS.get(&js_canonical(c)) {
        Some(letters) => format!("(?-i:[{letters}])"),
        None => format!("(?-i:{c})"),
    }
}

/// JavaScript pattern text (as titleClean.ts writes it) in this engine's syntax. A class ("[...]") of a pattern that
/// ignores case may hold no letter beyond ASCII: none does.
fn translate(js: &str, ignore_case: bool) -> String {
    let mut out = String::with_capacity(js.len() * 2);
    if ignore_case {
        out.push_str("(?i)");
    }
    let mut in_class = false;
    let mut rest = js;
    while let Some(c) = rest.chars().next() {
        if !in_class && rest.starts_with(NEVER) {
            out.push_str(r"(?-u:\b)(?-u:\B)");
            rest = &rest[NEVER.len()..];
            continue;
        }
        rest = &rest[c.len_utf8()..];
        match c {
            '\\' => {
                let Some(e) = rest.chars().next() else {
                    out.push('\\');
                    break;
                };
                rest = &rest[e.len_utf8()..];
                match e {
                    's' => out.push_str(JS_S),
                    'b' if !in_class => out.push_str(r"(?-u:\b)"),
                    'd' => out.push_str("[0-9]"),
                    _ => {
                        out.push('\\');
                        out.push(e);
                    }
                }
            }
            '[' if !in_class => {
                in_class = true;
                out.push('[');
            }
            ']' if in_class => {
                in_class = false;
                out.push(']');
            }
            '.' if !in_class => out.push_str(JS_DOT),
            _ if ignore_case && !in_class && !c.is_ascii() => out.push_str(&any_case(c)),
            _ => out.push(c),
        }
    }
    out
}

/// A pattern written as JavaScript pattern text, in this engine's syntax (see `translate`).
/// For patterns of the code itself.
pub fn compile(js: &str, ignore_case: bool) -> Regex {
    try_compile(js, ignore_case).expect("title cleaning pattern")
}

/// `compile` for a pattern with an admin's words in it. Err: larger than the engine takes.
pub fn try_compile(js: &str, ignore_case: bool) -> Result<Regex, regex::Error> {
    Regex::new(&translate(js, ignore_case))
}

/// titleClean.ts ISO_LANGUAGE_NAMES, in its order (a name's first code is its code).
const ISO_LANGUAGES: &[(&str, &str)] = &[
    ("en", "English"),
    ("hi", "Hindi"),
    ("ta", "Tamil"),
    ("te", "Telugu"),
    ("ml", "Malayalam"),
    ("kn", "Kannada"),
    ("bn", "Bengali"),
    ("mr", "Marathi"),
    ("gu", "Gujarati"),
    ("pa", "Punjabi"),
    ("ur", "Urdu"),
    ("or", "Odia"),
    ("as", "Assamese"),
    ("ne", "Nepali"),
    ("si", "Sinhala"),
    ("th", "Thai"),
    ("ko", "Korean"),
    ("ja", "Japanese"),
    ("zh", "Chinese"),
    ("cn", "Chinese"),
    ("es", "Spanish"),
    ("fr", "French"),
    ("de", "German"),
    ("it", "Italian"),
    ("pt", "Portuguese"),
    ("ru", "Russian"),
    ("ar", "Arabic"),
    ("tr", "Turkish"),
    ("vi", "Vietnamese"),
    ("id", "Indonesian"),
    ("ms", "Malay"),
    ("tl", "Filipino"),
    ("nl", "Dutch"),
    ("pl", "Polish"),
    ("sv", "Swedish"),
    ("fa", "Persian"),
    ("he", "Hebrew"),
    ("el", "Greek"),
    ("cs", "Czech"),
    ("ro", "Romanian"),
    ("hu", "Hungarian"),
    ("uk", "Ukrainian"),
    ("da", "Danish"),
    ("fi", "Finnish"),
    ("no", "Norwegian"),
    ("dz", "Dzongkha"),
    ("cr", "Cree"),
    ("ab", "Abkhazian"),
    ("os", "Ossetian"),
    ("bo", "Tibetan"),
    ("ik", "Inupiaq"),
];

/// titleClean.ts ISO_CODE_OF_NAME.get(name).
fn iso_code_of_name(name: &str) -> Option<&'static str> {
    ISO_LANGUAGES
        .iter()
        .find(|(_, n)| *n == name)
        .map(|(c, _)| *c)
}

/// titleClean.ts knownLanguageName.
fn known_language_name(code: Option<&str>) -> Option<&'static str> {
    let code = code?.to_lowercase();
    ISO_LANGUAGES
        .iter()
        .find(|(c, _)| *c == code)
        .map(|(_, n)| *n)
}

static AUDIO_TAG_RE: LazyLock<Regex> =
    LazyLock::new(|| compile(r"^(?:dub|dual|multi|triaudio)", true));
static DUBBED_RE: LazyLock<Regex> = LazyLock::new(|| compile(r"\bdubb?(?:ed)?\b", true));
static SOUTH_RE: LazyLock<Regex> = LazyLock::new(|| compile(r"\bsouth\b", true));
static DUB_RE: LazyLock<Regex> = LazyLock::new(|| compile(r"\bdub", true));
static SUB_WORD_RE: LazyLock<Regex> =
    LazyLock::new(|| compile(r"\bsub(?:s|bed|titles?|titled)?\b", false));

/// versionLabel.ts unnamedAudio: the audio of a copy whose category and title name no language.
fn unnamed_audio(
    name: &str,
    category: Option<&str>,
    name_tags: &[String],
    measured: bool,
    original: Option<&str>,
) -> Option<String> {
    let audio_tags: Vec<&str> = name_tags
        .iter()
        .map(String::as_str)
        .filter(|t| AUDIO_TAG_RE.is_match(t))
        .collect();
    if !audio_tags.is_empty() {
        return measured.then(|| audio_tags.join(" "));
    }
    if DUB_RE.is_match(category.unwrap_or("")) || DUBBED_RE.is_match(name) {
        return Some("Dubbed".into());
    }
    Some(
        known_language_name(original)
            .unwrap_or("Original Audio")
            .into(),
    )
}

/// titleClean.ts categoryLanguageRes: per language with a code (first-seen order), a whole-word
/// pattern over its own name and its default spellings of 4+ letters without a space.
static CATEGORY_LANGUAGES: LazyLock<Vec<(&'static str, Regex)>> = LazyLock::new(|| {
    let mut names: Vec<&'static str> = Vec::new();
    for (_, n) in ISO_LANGUAGES {
        if !names.contains(n) {
            names.push(n);
        }
    }
    names
        .into_iter()
        .map(|name| {
            let mut set: Vec<String> = vec![name.to_lowercase()];
            if let Some((_, list)) = LANGUAGE_ALIASES.iter().find(|(l, _)| *l == name) {
                for sp in *list {
                    if sp.len() > 3 && !sp.contains(' ') && !set.iter().any(|x| x == sp) {
                        set.push(sp.to_string());
                    }
                }
            }
            let re = format!(r"(?:^|[^\p{{L}}])(?:{})(?:$|[^\p{{L}}])", set.join("|"));
            (name, Regex::new(&re).expect("category language pattern"))
        })
        .collect()
});

/// False for a name with U+017F or U+212A: this engine's case folding matches those to ASCII
/// letters and JavaScript's does not. A pattern gets such a name by way of `lend`.
pub fn exact(name: &str) -> bool {
    !name.contains([LONG_S, KELVIN])
}

const LONG_S: char = '\u{17f}';
const KELVIN: char = '\u{212a}';
/// A small letter without a capital and a capital without a small one.
const STAND_INS: [char; 2] = ['\u{138}', '\u{3d2}'];

/// `name` for a pattern without case: the two letters of `exact` as others of their kind that nothing here folds, so
/// a letter, as in JavaScript, and never an "s" or a "k".
pub fn lend(name: &str) -> Cow<'_, str> {
    if exact(name) || name.contains(STAND_INS) {
        return Cow::Borrowed(name);
    }
    let [small, capital] = STAND_INS.map(String::from);
    Cow::Owned(name.replace(LONG_S, &small).replace(KELVIN, &capital))
}

/// The patterns built from the lists (defaults, with one portal's changes).
pub struct Rules {
    aliases: HashMap<String, String>,
    quality_re: Regex,
    language_token_re: Regex,
    sub_tag_re: Regex,
    short_codes: HashSet<String>,
    variant_re: Regex,
    tag_before: Regex,
    tag_after: Regex,
    channel_prefix_re: Regex,
    split_re: Regex,
    only_year_re: Regex,
    turkish_tag_re: Regex,
    turkish_label_re: Regex,
    empty_brackets_re: Regex,
    spaces_re: Regex,
    edge_re: Regex,
    colon_re: Regex,
    /// channelNames.ts buildPrefix's canonical map: spelling -> channel name.
    channel_canon: HashMap<String, String>,
}

impl Rules {
    /// The rules with these changes; without them when they cannot be made (too many words: refused when they are
    /// saved, so only older ones).
    pub fn new(edits: Option<&Edits>) -> Rules {
        Self::try_new(edits).unwrap_or_else(|error| {
            crate::log::log(serde_json::json!({
                "event": "title_words_not_used", "error": error.to_string(),
            }));
            Self::try_new(None).expect("the rules without changes")
        })
    }

    /// Err: these changes make a pattern larger than the engine takes.
    pub fn try_new(edits: Option<&Edits>) -> Result<Rules, regex::Error> {
        let empty = Edits::default();
        let e = edits.unwrap_or(&empty);
        let lower_trim = |s: &String| js_trim(s).to_lowercase();

        let removed_tags: HashSet<String> = e.tags_remove.iter().map(lower_trim).collect();
        let quality_tags: Vec<String> = QUALITY_TAGS
            .iter()
            .filter(|t| !removed_tags.contains(&word_of(t)))
            .map(|t| t.to_string())
            .chain(
                e.tags_add
                    .iter()
                    .map(|w| escape_word(w))
                    .filter(|w| !w.is_empty()),
            )
            .collect();

        // spelling -> language, in insertion order (a Map): the order, and the language
        // (a later set wins).
        let mut spellings: Vec<String> = Vec::new();
        let mut aliases: HashMap<String, String> = HashMap::new();
        let removed_spellings: HashSet<String> = e.lang_remove.iter().map(lower_trim).collect();
        for (canonical, list) in LANGUAGE_ALIASES {
            for alias in *list {
                let a = alias.to_lowercase();
                if !removed_spellings.contains(&a) {
                    if !spellings.contains(&a) {
                        spellings.push(a.clone());
                    }
                    aliases.insert(a, canonical.to_string());
                }
            }
        }
        for (spelling, language) in &e.lang_add {
            let s = collapse_spaces(&js_trim(spelling).to_lowercase());
            let language = js_trim(language);
            if !s.is_empty() && !language.is_empty() {
                if !spellings.contains(&s) {
                    spellings.push(s.clone());
                }
                aliases.insert(s, language.to_string());
            }
        }
        let spelling_res: Vec<String> = spellings.iter().map(|s| escape_js(s)).collect();
        let language_alternation = alt(spelling_res.clone());
        let language_sub = format!(r"(?:{language_alternation})\s+Sub(?:bed|titled)?");
        let variant_alternation = alt(spelling_res
            .iter()
            .cloned()
            .chain(quality_tags.iter().cloned())
            .chain([language_sub.clone()])
            .collect());
        let neighbour_tags = alt(spellings
            .iter()
            .filter(|a| js_len(a) > 3)
            .map(|a| escape_js(a))
            .chain(quality_tags.iter().cloned())
            .chain([language_sub])
            .collect());

        let removed_channels: HashSet<String> = e
            .channels_remove
            .iter()
            .map(|s| collapse_spaces(&lower_trim(s)))
            .collect();
        let mut channel_prefixes: Vec<String> = Vec::new();
        for (base, rest) in CHANNEL_FAMILIES {
            channel_prefixes.push(base.to_string());
            channel_prefixes.extend(rest.iter().map(|w| format!(r"{base}\s+{w}")));
        }
        channel_prefixes.extend(CHANNEL_SINGLES.iter().map(|s| s.to_string()));
        channel_prefixes.push("Untold".into());
        channel_prefixes.push(r"Untold\s+UK".into());
        let channel_prefixes: Vec<String> = channel_prefixes
            .into_iter()
            .filter(|f| !removed_channels.contains(&word_of(f)))
            .chain(
                e.channels_add
                    .iter()
                    .map(|w| escape_word(w))
                    .filter(|w| !w.is_empty()),
            )
            .collect();

        let channel_aliases = channel_aliases(e);
        Ok(Rules {
            aliases,
            quality_re: try_compile(&format!(r"\b({})\b", alt(quality_tags)), true)?,
            language_token_re: try_compile(&format!(r"\b({language_alternation})\b"), true)?,
            sub_tag_re: try_compile(
                &format!(r"\b({language_alternation})\s+Sub(?:bed|titled)?\b"),
                true,
            )?,
            short_codes: spellings
                .iter()
                .filter(|a| js_len(a) <= 3)
                .cloned()
                .collect(),
            variant_re: try_compile(&format!(r"\b({variant_alternation})\b"), true)?,
            tag_before: try_compile(&format!(r"\b(?:{neighbour_tags})$"), true)?,
            tag_after: try_compile(&format!(r"^(?:{neighbour_tags})\b"), true)?,
            channel_prefix_re: try_compile(
                &format!(r"^({})\b\s*([:|\-])?\s*", alt(channel_prefixes)),
                true,
            )?,
            split_re: try_compile(&split_pattern(&channel_aliases), true)?,
            only_year_re: try_compile(r"^[\s(\[]*(?:19|20)\d{2}[\s)\]]*$", false)?,
            turkish_tag_re: try_compile(r"\s*[-–(\[]\s*turkish\s*[)\]]?\s*$", true)?,
            turkish_label_re: try_compile(
                r"^\s*(?:turkish(?:\s+dramas?)?|web\s+series)\s*:\s*",
                true,
            )?,
            empty_brackets_re: try_compile(r"[\[\(]\s*[\]\)]", false)?,
            spaces_re: try_compile(r"\s+", false)?,
            edge_re: try_compile(r"^[\s\-:|,]+|[\s\-:|,]+$", false)?,
            colon_re: try_compile(r"\s*:\s*", false)?,
            channel_canon: channel_aliases.into_iter().collect(),
        })
    }

    /// channelNames.ts splitChannel: (the spelling matched, the title after it), when there is one.
    fn split_channel<'a>(&self, name: &'a str) -> Option<(&'a str, &'a str)> {
        let c = self.split_re.captures(name)?;
        let title = c.get(2)?.as_str();
        if js_trim(title).is_empty() || self.only_year_re.is_match(title) {
            return None;
        }
        Some((c.get(1)?.as_str(), js_trim(title)))
    }

    fn strip_channel_prefix<'a>(&self, name: &'a str) -> &'a str {
        let Some(c) = self.channel_prefix_re.captures(name) else {
            return name;
        };
        let prefix = c.get(1).map_or("", |m| m.as_str());
        let sep = c.get(2).map(|m| m.as_str());
        if sep == Some(":") || sep == Some("|") || js_trim(prefix).chars().any(is_js_space) {
            &name[c.get(0).map_or(0, |m| m.end())..]
        } else {
            name
        }
    }

    fn strip_variant_tags(&self, s: &str) -> String {
        self.variant_re
            .replace_all(s, |c: &Captures| {
                let m = c.get(0).expect("whole match");
                let text = m.as_str();
                if !self.short_codes.contains(&text.to_lowercase()) {
                    return String::new();
                }
                let before = s[..m.start()].trim_end_matches(is_js_space);
                let after = s[m.end()..].trim_start_matches(is_js_space);
                if before.is_empty() {
                    return text.to_string();
                }
                let caps_at_end = after.is_empty()
                    && js_len(text) >= 2
                    && text == text.to_uppercase()
                    && before != before.to_uppercase();
                let marked = caps_at_end
                    || before.ends_with(['-', '–', '(', '[', '|', ':', ',', '/'])
                    || after.starts_with([')', ']'])
                    || self.tag_before.is_match(before)
                    || self.tag_after.is_match(after);
                if marked {
                    String::new()
                } else {
                    text.to_string()
                }
            })
            .into_owned()
    }

    fn strip_noise(&self, name: &str) -> String {
        let a = self.strip_channel_prefix(name);
        let b = self.turkish_label_re.replacen(a, 1, "");
        let c = self.turkish_tag_re.replacen(&b, 1, "");
        let d = self.strip_variant_tags(&c);
        let e = self.empty_brackets_re.replace_all(&d, " ");
        let f = self.spaces_re.replace_all(&e, " ");
        let g = self.edge_re.replace_all(&f, "");
        js_trim(&g).to_string()
    }

    /// titleClean.ts stripReleaseNoise.
    pub fn strip_release_noise(&self, name: &str) -> String {
        let Cow::Owned(lent) = lend(name) else {
            return self.strip_exact(name);
        };
        let [small, capital] = STAND_INS;
        let stripped = self.strip_exact(&lent).replace(small, "\u{17f}");
        stripped.replace(capital, "\u{212a}")
    }

    fn strip_exact(&self, name: &str) -> String {
        if let Some((_, title)) = self.split_channel(name) {
            let rest = self.strip_noise(title);
            if !rest.is_empty() {
                return rest;
            }
        }
        self.strip_noise(name)
    }

    /// titleClean.ts normalizeTitleKey.
    pub fn normalize_title_key(&self, name: &str) -> String {
        let stripped = self.strip_release_noise(name).to_lowercase();
        let colons = self.colon_re.replace_all(&stripped, " ");
        let collapsed = self.spaces_re.replace_all(&colons, " ");
        let collapsed = js_trim(&collapsed);
        if collapsed.is_empty() {
            js_trim(name).to_lowercase()
        } else {
            collapsed.to_string()
        }
    }

    /// The language a matched spelling stands for (the aliases Map, keyed by lowercase).
    fn alias_of(&self, spelling: &str) -> Option<&str> {
        self.aliases
            .get(&spelling.to_lowercase())
            .map(String::as_str)
    }

    /// titleClean.ts extractQualityTags: the distinct tags in `name`, as written, in order.
    pub fn quality_tags(&self, name: &str) -> Vec<String> {
        let mut seen: HashSet<String> = HashSet::new();
        let mut tags = Vec::new();
        for m in self.quality_re.find_iter(&lend(name)) {
            let tag = js_trim(m.as_str());
            if seen.insert(tag.to_uppercase()) {
                tags.push(tag.to_string());
            }
        }
        tags
    }

    /// titleClean.ts extractLanguageInfo: (audio, subtitles).
    fn language_info(&self, name: &str) -> (Option<&str>, Option<&str>) {
        let name: &str = &lend(name);
        let sub = self.sub_tag_re.captures(name);
        let subtitles = sub.as_ref().and_then(|c| self.alias_of(c.get(1)?.as_str()));
        let remaining = match sub.as_ref().and_then(|c| c.get(0)) {
            Some(m) => format!("{}{}", &name[..m.start()], &name[m.end()..]),
            None => name.to_string(),
        };
        let audio = remaining
            .rfind(['-', '(', '['])
            .and_then(|i| self.language_token_re.captures(&remaining[i..]))
            .and_then(|c| self.alias_of(c.get(1)?.as_str()));
        (audio, subtitles)
    }

    /// versionLabel.ts iptvVersionLabel. None (left to Node) where this cannot match Node exactly.
    pub fn version_label(
        &self,
        name: &str,
        category: Option<&str>,
        measured: Option<&str>,
        original: Option<&str>,
    ) -> Option<String> {
        let name: &str = &lend(name);
        let category = category.map(lend);
        let category = category.as_deref();
        let measured = measured.filter(|m| !m.is_empty());
        let subtitles = self.language_info(name).1;
        let audio = self.audio_language_of(name, category);
        let audio = Some(audio.as_str()).filter(|a| !a.is_empty());
        let name_tags = self.quality_tags(name);
        let language = match (audio, subtitles) {
            (Some(a), Some(s)) if a != s => Some(format!("{a} (+ {s} Subtitles)")),
            (Some(a), _) => Some(a.to_string()),
            (None, Some(s)) => Some(format!("Original Audio ({s} Subtitles)")),
            (None, None) => unnamed_audio(name, category, &name_tags, measured.is_some(), original),
        };
        let tags = match measured {
            Some(m) => vec![m.to_string()],
            None => name_tags,
        };
        let joined = tags.join(" ");
        Some(match language {
            Some(l) if tags.is_empty() => l,
            Some(l) => format!("{l} {joined}"),
            None => joined,
        })
    }

    /// titleClean.ts channelOf: the channel a title airs on, when its name starts with one and
    /// a real title follows.
    pub fn channel_of(&self, name: &str) -> Option<String> {
        let name = lend(name);
        let (spelling, title) = self.split_channel(&name)?;
        if self.strip_noise(title).is_empty() {
            return None;
        }
        let key = collapse_spaces(&spelling.to_lowercase());
        Some(
            self.channel_canon
                .get(&key)
                .cloned()
                .unwrap_or_else(|| spelling.to_string()),
        )
    }

    /// seasonParts.ts audioLanguageOf: the audio language of one provider copy; "" when none.
    pub fn audio_language_of(&self, name: &str, category: Option<&str>) -> String {
        let cat: &str = &lend(category.unwrap_or(""));
        if SOUTH_RE.is_match(cat) && DUB_RE.is_match(cat) {
            return "Hindi".to_string();
        }
        let from_category = (!cat.is_empty())
            .then(|| self.language_token_re.captures(cat))
            .flatten()
            .and_then(|c| self.alias_of(c.get(1)?.as_str()));
        from_category
            .or_else(|| self.language_info(name).0)
            .unwrap_or("")
            .to_string()
    }

    /// titleClean.ts languageOfCategory: an ISO 639-1 code, or None (no language, several, or subtitles).
    pub fn language_of_category(&self, title: Option<&str>) -> Option<String> {
        let t = title.unwrap_or("").to_lowercase();
        let t = lend(&t);
        if t.is_empty() || SUB_WORD_RE.is_match(&t) {
            return None;
        }
        let mut found = CATEGORY_LANGUAGES
            .iter()
            .filter(|(_, re)| re.is_match(&t))
            .map(|(name, _)| *name);
        let only = found.next()?;
        if found.next().is_some() {
            return None;
        }
        iso_code_of_name(only).map(String::from)
    }

    /// titleClean.ts languageCodeOfName: "Hindi" -> "hi".
    pub fn language_code_of_name(&self, language: &str) -> Option<String> {
        iso_code_of_name(language).map(String::from)
    }

    /// discover/index.ts toMediaItem's title: (the channel, the name shown). `trimmed` is the
    /// stored trimmedName and `year` the stored year, "" when null.
    pub fn card_title(&self, name: &str, trimmed: &str, year: &str) -> (Option<String>, String) {
        let network = self.channel_of(name);
        let own = || {
            if trimmed.is_empty() {
                name.to_string()
            } else {
                trimmed.to_string()
            }
        };
        let cleaned = if network.is_some() {
            let stripped = self.strip_release_noise(name);
            if stripped.is_empty() { own() } else { stripped }
        } else {
            own()
        };
        // "Kim's Convenience 2016" -> "Kim's Convenience": a trailing year equal to the title's own.
        let year = js_trim(year);
        let without_year = if year.len() == 4 && year.bytes().all(|b| b.is_ascii_digit()) {
            let re = compile(&format!(r"[\s_\-]*[(\[]?{year}[)\]]?\s*$"), false);
            js_trim(&re.replacen(&cleaned, 1, "")).to_string()
        } else {
            cleaned.clone()
        };
        let shown = if without_year.is_empty() {
            cleaned
        } else {
            without_year
        };
        (network, shown)
    }

    /// shared.ts withTitleKey: (`title_key`, `clean_name`) for an item's name and its year
    /// text (`item.year || item.releaseDate`).
    pub fn title_fields(&self, name: &str, year: &str) -> (String, String) {
        let stripped = self.strip_release_noise(name);
        let cleaned = if stripped.is_empty() {
            name.to_string()
        } else {
            stripped
        };
        let digits: String = year.chars().take(4).collect();
        let no_year = if digits.len() == 4 && digits.bytes().all(|b| b.is_ascii_digit()) {
            let re = compile(&format!(r"[\s_\-]*[(\[]?{digits}[)\]]?\s*$"), false);
            js_trim(&re.replacen(&cleaned, 1, "")).to_string()
        } else {
            cleaned.clone()
        };
        let clean_name = if no_year.is_empty() { cleaned } else { no_year };
        (self.normalize_title_key(name), clean_name)
    }
}

/// channelNames.ts buildPrefix's aliases, in its order: (spelling, canonical name).
fn channel_aliases(e: &Edits) -> Vec<(String, String)> {
    let removed: HashSet<String> = e
        .channels_remove
        .iter()
        .map(|s| js_trim(s).to_lowercase())
        .collect();
    let mut aliases: Vec<(String, String)> = Vec::new();
    for (canonical, list) in CHANNELS {
        if removed.contains(&canonical.to_lowercase()) {
            continue;
        }
        aliases.extend(
            list.iter()
                .filter(|a| !removed.contains(**a))
                .map(|a| (a.to_string(), canonical.to_string())),
        );
    }
    for name in &e.channels_add {
        let alias = collapse_spaces(&js_trim(name).to_lowercase());
        if !alias.is_empty() && !aliases.iter().any(|(a, _)| *a == alias) {
            aliases.push((alias, js_trim(name).to_string()));
        }
    }
    aliases
}

/// channelNames.ts buildPrefix: `^\s*(<spelling>)\s*[:|]\s*(.+)$`, longest spelling first.
fn split_pattern(aliases: &[(String, String)]) -> String {
    let mut spellings: Vec<&String> = aliases.iter().map(|(a, _)| a).collect();
    spellings.sort_by_key(|a| std::cmp::Reverse(js_len(a)));
    let alternation = if spellings.is_empty() {
        NEVER.to_string()
    } else {
        spellings
            .iter()
            .map(|a| escape_js(a).replace(' ', r"\s+"))
            .collect::<Vec<_>>()
            .join("|")
    };
    format!(r"^\s*({alternation})\s*[:|]\s*(.+)$")
}

/// Rules per set of changes, kept for the last one seen (the stamp rarely changes).
#[derive(Default)]
pub struct RulesCache(std::sync::Mutex<Option<(Option<Edits>, std::sync::Arc<Rules>)>>);

impl RulesCache {
    pub fn new() -> RulesCache {
        RulesCache(std::sync::Mutex::new(None))
    }

    pub fn get(&self, edits: Option<&Edits>) -> std::sync::Arc<Rules> {
        let mut slot = self
            .0
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        if let Some((e, rules)) = slot.as_ref()
            && e.as_ref() == edits
        {
            return rules.clone();
        }
        let rules = std::sync::Arc::new(Rules::new(edits));
        *slot = Some((edits.cloned(), rules.clone()));
        rules
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn cases() -> Value {
        let text = std::fs::read_to_string(crate::testing::cases().join("title-clean.json"))
            .expect(
                "recorded cases (node scripts/in-temp.mjs rust/tests/cases/gen-title-clean.ts)",
            );
        serde_json::from_str(&text).expect("cases JSON")
    }

    #[test]
    fn titles_are_cleaned_as_node_cleans_them() {
        let all = cases();
        let mut checked = 0;
        for set in all["sets"].as_array().expect("sets") {
            let edits = Edits::from_stamp(&set["edits"]).expect("edits apply");
            let rules = Rules::new(edits.as_ref());
            for case in set["names"].as_array().expect("names") {
                let name = case["name"].as_str().expect("name");
                let year = case["year"].as_str().unwrap_or("");
                assert_eq!(
                    rules.strip_release_noise(name),
                    case["stripped"].as_str().expect("stripped"),
                    "{name:?} ({})",
                    set["label"]
                );
                let (key, clean) = rules.title_fields(name, year);
                assert_eq!(
                    key,
                    case["key"].as_str().expect("key"),
                    "{name:?} ({})",
                    set["label"]
                );
                assert_eq!(
                    clean,
                    case["clean"].as_str().expect("clean"),
                    "{name:?} {year:?} ({})",
                    set["label"]
                );
                checked += 1;
            }
        }
        assert!(checked > 1000, "only {checked} names checked");
    }

    #[test]
    fn letters_are_the_same_in_any_case_where_they_are_to_node() {
        let all = cases();
        let letters = |key: &str| -> Vec<String> {
            serde_json::from_value(all["letters"][key].clone()).expect("letters")
        };
        let (same, alone) = (letters("same"), letters("alone"));
        assert!(same.len() > 1000 && alone.len() > 10);
        for group in &same {
            let first = group.chars().next().expect("a letter");
            let found = SAME_LETTERS.get(&js_canonical(first));
            assert_eq!(found, Some(group));
        }
        for letter in alone.iter().flat_map(|l| l.chars()) {
            let found = SAME_LETTERS.get(&js_canonical(letter));
            assert_eq!(found, None, "{letter:?}");
        }
    }

    #[test]
    fn version_labels_are_made_as_node_makes_them() {
        let text = std::fs::read_to_string(crate::testing::cases().join("version-label.json"))
            .expect(
                "recorded cases (node scripts/in-temp.mjs rust/tests/cases/gen-version-label.ts)",
            );
        let all: Value = serde_json::from_str(&text).expect("cases JSON");
        let (mut answered, mut odd) = (0, 0);
        for set in all["sets"].as_array().expect("sets") {
            let edits = Edits::from_stamp(&set["edits"]).expect("edits apply");
            let rules = Rules::new(edits.as_ref());
            for case in set["cases"].as_array().expect("cases") {
                let name = case[0].as_str().expect("name");
                let got =
                    rules.version_label(name, case[1].as_str(), case[2].as_str(), case[4].as_str());
                if let Some(label) = got {
                    assert_eq!(
                        label,
                        case[3].as_str().expect("label"),
                        "{case} ({})",
                        set["label"]
                    );
                    answered += 1;
                    odd += usize::from(!exact(name));
                }
            }
        }
        assert!(answered > 2000, "only {answered} labels answered");
        assert!(odd >= 20, "only {odd} with a letter of `exact`");
    }

    #[test]
    fn letters_that_fold_to_ascii_elsewhere_are_kept_as_node_keeps_them() {
        let all = cases();
        let odd = all["odd"].as_array().expect("odd");
        let sets = all["sets"].as_array().expect("sets");
        for case in odd {
            let set = sets.iter().find(|set| set["label"] == case["set"]);
            let edits = Edits::from_stamp(&set.expect("its set")["edits"]).expect("edits apply");
            let name = case["name"].as_str().expect("name");
            assert!(!exact(name), "{name:?}");
            let stripped = Rules::new(edits.as_ref()).strip_release_noise(name);
            assert_eq!(stripped, case["stripped"].as_str().unwrap(), "{name:?}");
        }
        assert!(odd.len() >= 20);
    }

    #[test]
    fn a_title_with_such_a_letter_has_its_key_and_name() {
        let rules = Rules::new(None);
        let fields = |name: &str| rules.title_fields(name, "");
        let of = |key: &str, name: &str| (key.to_string(), name.to_string());
        let want = of("mi\u{17f}sion", "Mi\u{17f}sion");
        assert_eq!(fields("Mi\u{17f}sion HD"), want);
        // toLowerCase makes a plain "k" of this one.
        let want = of("king harbour", "\u{212a}ing Harbour");
        assert_eq!(fields("\u{212a}ing Harbour 4K"), want);
    }

    #[test]
    fn changes_this_cannot_apply_exactly_are_left_to_node() {
        assert_eq!(Edits::from_stamp(&Value::Null), Some(None));
        let not_a_word = serde_json::json!({ "tags": { "add": [7] } });
        assert_eq!(Edits::from_stamp(&not_a_word), None);
    }

    #[test]
    fn channels_and_languages_are_found_as_node_finds_them() {
        let text = std::fs::read_to_string(crate::testing::cases().join("cards.json"))
            .expect("recorded cases (node scripts/in-temp.mjs rust/tests/cases/gen-cards.ts)");
        let all: Value = serde_json::from_str(&text).expect("cases JSON");
        let (mut checked, mut odd) = (0, 0);
        for set in all["helpers"].as_array().expect("helpers") {
            let edits = Edits::from_stamp(&set["edits"]).expect("edits apply");
            let rules = Rules::new(edits.as_ref());
            for case in set["names"].as_array().expect("names") {
                let name = case[0].as_str().expect("name");
                odd += usize::from(!exact(name));
                let at = |i: usize| case[i].as_str().map(String::from);
                let label = format!("{name:?} ({})", set["label"]);
                assert_eq!(rules.channel_of(name), at(1), "channel_of {label}");
                assert_eq!(
                    rules.language_of_category(Some(name)),
                    at(2),
                    "language_of_category {label}"
                );
                assert_eq!(
                    rules.audio_language_of(name, None),
                    case[3].as_str().expect("audio"),
                    "audio_language_of {label}"
                );
                assert_eq!(
                    rules.audio_language_of("Some Movie", Some(name)),
                    case[4].as_str().expect("audio of category"),
                    "audio_language_of category {label}"
                );
                assert_eq!(
                    rules.language_code_of_name(name),
                    at(5),
                    "language_code_of_name {label}"
                );
                checked += 1;
            }
        }
        assert!(checked >= 300, "only {checked} names checked");
        assert!(odd >= 2, "no name with a letter of `exact`");
    }

    #[test]
    fn words_no_pattern_can_hold_leave_the_rules_as_they_were() {
        let edits = Edits {
            tags_add: (0..5_000)
                .map(|n| format!("{n}{}", "word".repeat(60)))
                .collect(),
            ..Edits::default()
        };
        assert!(Rules::try_new(Some(&edits)).is_err());
        let (kept, usual) = (Rules::new(Some(&edits)), Rules::new(None));
        for name in [
            "Heat (1995) 4K HDR",
            "EN - The Wire S01 1080p",
            "Dune Hindi Dubbed",
        ] {
            assert_eq!(
                kept.strip_release_noise(name),
                usual.strip_release_noise(name)
            );
        }
    }
}
