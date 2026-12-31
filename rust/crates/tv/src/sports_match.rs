//! The text matching of Sports, exactly as Node's content/sports.ts does it: `norm`, the needles
//! of a game, which programme names count as live, the strict match of scheduled games to the
//! guide, and the matches read from the guide itself (`guideGamesFrom`).
//! rust/tests/cases/sports.json is recorded from Node's own functions.
//!
//! `norm` is NFKD, marks removed, lowercase (with the final sigma), then every run of what is not
//! a letter or a number is one space. The tables of sports_fold.in are what this Node's engine
//! does for each character (gen-sports.ts writes them and checks them against `norm` itself), so
//! no Unicode version of ours is involved. A text with a lone surrogate cannot exist here: the
//! caller leaves such a message to Node (`exact`).
//!
//! Sizes are cut by UTF-16 units as JS does (`slice(0, 160)`); a cut through a pair of units gives
//! text no Rust string can hold: those answers are left to Node (`exact` false). Without Node the half character
//! is shown as a replacement sign: one long name must not take all of Sports with it.

use regex::Regex;
use std::collections::{BTreeSet, HashMap, HashSet};
use std::sync::LazyLock;

include!("sports_fold.in");

pub const HOUR_MS: i64 = 3_600_000;
pub const DAY_MS: i64 = 24 * HOUR_MS;
/// Most channels a game lists.
pub const MAX_CHANNELS: usize = 6;

// ---- Characters ---------------------------------------------------------------------------

fn lookup<'a>(table: &'a [(u32, &'a str)], c: u32) -> Option<&'a str> {
    table
        .binary_search_by_key(&c, |e| e.0)
        .ok()
        .map(|i| table[i].1)
}

fn in_ranges(table: &[(u32, u32)], c: u32) -> bool {
    table
        .binary_search_by(|&(lo, hi)| {
            if hi < c {
                std::cmp::Ordering::Less
            } else if lo > c {
                std::cmp::Ordering::Greater
            } else {
                std::cmp::Ordering::Equal
            }
        })
        .is_ok()
}

/// NFKD of one character with the marks gone (`normalize("NFKD").replace(/\p{M}+/gu, "")`).
fn decompose(c: char, out: &mut Vec<char>) {
    let u = c as u32;
    if u < 0x80 {
        out.push(c);
    } else if (0xac00..=0xd7a3).contains(&u) {
        // A Hangul syllable: its jamo.
        let s = u - 0xac00;
        let jamo = [0x1100 + s / 588, 0x1161 + (s % 588) / 28, 0x11a7 + s % 28];
        let count = if s.is_multiple_of(28) { 2 } else { 3 };
        out.extend(jamo[..count].iter().filter_map(|j| char::from_u32(*j)));
    } else if in_ranges(DROPPED, u) {
        // A mark: gone.
    } else if let Some(text) = lookup(DECOMPOSED, u) {
        out.extend(text.chars());
    } else {
        out.push(c);
    }
}

fn is_cased(c: char) -> bool {
    let u = c as u32;
    if u < 0x80 {
        c.is_ascii_alphabetic()
    } else {
        in_ranges(CASED, u)
    }
}

fn is_ignorable(c: char) -> bool {
    in_ranges(CASE_IGNORABLE, c as u32)
}

/// Whether the sigma at `i` closes a word: a cased letter before it (case-ignorable characters
/// skipped) and none after.
fn final_sigma(chars: &[char], i: usize) -> bool {
    let before = chars[..i].iter().rev().find(|c| !is_ignorable(**c));
    let after = chars[i + 1..].iter().find(|c| !is_ignorable(**c));
    before.is_some_and(|c| is_cased(*c)) && !after.is_some_and(|c| is_cased(*c))
}

fn is_word(c: char) -> bool {
    let u = c as u32;
    if u < 0x80 {
        c.is_ascii_alphanumeric()
    } else {
        in_ranges(WORD, u)
    }
}

/// Lowercase words without accents or punctuation, padded with spaces for whole-word tests ("" when
/// there are none): sports.ts `norm`.
pub fn norm(s: &str) -> String {
    let mut chars: Vec<char> = Vec::with_capacity(s.len());
    for c in s.chars() {
        decompose(c, &mut chars);
    }
    let mut out = String::with_capacity(chars.len() + 2);
    let mut gap = false;
    let push = |c: char, out: &mut String, gap: &mut bool| {
        if is_word(c) {
            if *gap && !out.is_empty() {
                out.push(' ');
            }
            *gap = false;
            out.push(c);
        } else {
            *gap = true;
        }
    };
    for (i, &c) in chars.iter().enumerate() {
        let u = c as u32;
        if u < 0x80 {
            push(c.to_ascii_lowercase(), &mut out, &mut gap);
        } else if u == 0x3a3 {
            push(
                if final_sigma(&chars, i) { 'ς' } else { 'σ' },
                &mut out,
                &mut gap,
            );
        } else if let Some(lower) = lookup(LOWERED, u) {
            for l in lower.chars() {
                push(l, &mut out, &mut gap);
            }
        } else {
            push(c, &mut out, &mut gap);
        }
    }
    if out.is_empty() {
        out
    } else {
        format!(" {out} ")
    }
}

/// JavaScript's \s (and trim) for one UTF-16 unit.
pub fn is_js_space(u: u16) -> bool {
    matches!(
        u,
        0x09..=0x0d | 0x20 | 0xa0 | 0x1680 | 0x2000..=0x200a | 0x2028 | 0x2029 | 0x202f | 0x205f | 0x3000 | 0xfeff
    )
}

fn utf16_len(s: &str) -> usize {
    s.encode_utf16().count()
}

/// `s.slice(0, 160)`. None when the cut splits a pair of units (the result is not text).
pub fn slice160(s: &str) -> Option<String> {
    let units: Vec<u16> = s.encode_utf16().collect();
    if units.len() <= 160 {
        return Some(s.to_string());
    }
    String::from_utf16(&units[..160]).ok()
}

/// `slice160`; `is_alone`: nobody else answers, so a half character becomes a replacement sign.
fn programme_name(s: &str, is_alone: bool) -> Option<String> {
    slice160(s).or_else(|| {
        let units: Vec<u16> = s.encode_utf16().take(160).collect();
        is_alone.then(|| String::from_utf16_lossy(&units))
    })
}

// ---- Needles --------------------------------------------------------------------------------

/// One game as the matching sees it.
#[derive(Clone, Debug, PartialEq)]
pub struct Game {
    pub id: String,
    pub league: String,
    pub competition: String,
    pub sport: String,
    /// UTC date, "2026-10-23".
    pub date: String,
    /// Date.parse of that day's start, ms (Node sends it: V8 reads some odd dates its own way).
    pub day_ms: i64,
    pub start: Option<i64>,
    pub title: String,
    pub home: String,
    pub away: String,
    pub venue: String,
    pub status: String,
    pub broadcast: Vec<String>,
    pub url: String,
}

impl Game {
    /// sports.ts sortKey.
    pub fn sort_key(&self) -> i64 {
        self.start.unwrap_or(self.day_ms)
    }
}

/// "Everton FC" -> " everton "; None under 3 letters (too short to be safe).
fn team_needle(team: &str) -> Option<String> {
    let n = norm(team);
    let n = n.trim_matches(' ');
    // CLUB_WORDS /^(?:fc|afc|cf|sc|ac) | (?:fc|afc|cf|sc)$/g: the first at the start, the second at
    // the end, and never over the space the first one took.
    let from = ["fc ", "afc ", "cf ", "sc ", "ac "]
        .iter()
        .find(|p| n.starts_with(**p))
        .map_or(0, |p| p.len());
    let end = [" fc", " afc", " cf", " sc"]
        .iter()
        .find(|p| n.ends_with(**p) && n.len() - p.len() >= from)
        .map_or(n.len(), |p| n.len() - p.len());
    let n = n[from..end.max(from)].trim_matches(' ');
    (utf16_len(n) >= 3).then(|| format!(" {n} "))
}

/// What a programme name must hold for the game, None when it cannot be matched safely.
pub fn needles_of(home: &str, away: &str, title: &str) -> Option<Vec<String>> {
    if !home.is_empty() && !away.is_empty() {
        return match (team_needle(home), team_needle(away)) {
            (Some(a), Some(b)) if a != b => Some(vec![a, b]),
            _ => None,
        };
    }
    // No teams: the whole event name, at least two words.
    let t = norm(title);
    (!t.is_empty() && t.trim_matches(' ').contains(' ')).then(|| vec![t])
}

static NOT_LIVE: LazyLock<Regex> = LazyLock::new(|| {
    Regex::new(
        r" (?:highlights?|hl|replay|repeat|preview|review|rewind|classics?|magazine|reaction|recap|best of|goals|countdown|build up|extra) ",
    )
    .unwrap()
});

/// A programme name made ready for the needles; "" when it is not a live showing.
pub fn live_name(programme: &str) -> String {
    let p = norm(programme);
    if p.is_empty() || NOT_LIVE.is_match(&p) {
        String::new()
    } else {
        p
    }
}

pub fn programme_matches(programme: &str, needles: &[String]) -> bool {
    let p = live_name(programme);
    !p.is_empty() && needles.iter().all(|n| p.contains(n.as_str()))
}

// ---- The guide, as piece B gives it -----------------------------------------------------------

/// How Sports walks the TV guide (guide.rs implements it).
pub trait GuideWalk {
    /// Identifies the stored guide (epgServe.ts `rowKey`).
    fn row_key(&self) -> &str;
    /// The last programme end in the guide, unix seconds (`guideEnd`).
    fn end(&self) -> i64;
    /// Every programme with a name that overlaps [from, to) (unix seconds), channel by channel in
    /// the guide's order and by start within a channel: (channel id, name, start, stop)
    /// (`forEachProgramme`).
    fn for_each(&self, from: i64, to: i64, visit: &mut dyn FnMut(&str, &str, i64, i64));
}

#[derive(Clone, Debug, PartialEq)]
pub struct GameMatch {
    pub channel_id: String,
    pub programme: String,
}

/// Matches by game id for the scheduled games; `exact` false when a name could not be cut as JS does.
#[derive(Debug, Default)]
pub struct MatchSet {
    pub by_game: HashMap<String, Vec<GameMatch>>,
    pub exact: bool,
}

struct Window {
    from: i64,
    to: i64,
    starts_inside: bool,
    items: Vec<(usize, Vec<String>)>,
}

/// Channels whose guide shows each game (sports.ts matchGames): one scan per distinct window.
pub fn match_games<G: GuideWalk>(
    guide: &G,
    games: &[&Game],
    skip: &HashSet<String>,
    now_sec: i64,
) -> MatchSet {
    let end = guide.end();
    let mut windows: Vec<Window> = Vec::new();
    let mut index: HashMap<(i64, i64), usize> = HashMap::new();
    for (i, g) in games.iter().enumerate() {
        let Some(needles) = needles_of(&g.home, &g.away, &g.title) else {
            continue;
        };
        let (from, to, starts_inside) = match g.start {
            Some(start) => {
                let t = start.div_euclid(1000) + 15 * 60;
                (t, t + 1, false)
            }
            None => {
                let day = g.day_ms.div_euclid(1000);
                (day, day + 86400, true)
            }
        };
        if from >= end || to <= now_sec - 6 * 3600 {
            continue;
        }
        let at = *index.entry((from, to)).or_insert_with(|| {
            windows.push(Window {
                from,
                to,
                starts_inside,
                items: Vec::new(),
            });
            windows.len() - 1
        });
        windows[at].items.push((i, needles));
    }
    let mut set = MatchSet {
        by_game: HashMap::new(),
        exact: true,
    };
    // A guide repeats its names many times over, and the windows overlap: each name is read once.
    let mut lives: HashMap<String, String> = HashMap::new();
    for w in &windows {
        guide.for_each(w.from, w.to, &mut |channel, name, start, _stop| {
            if skip.contains(channel) {
                return;
            }
            if w.starts_inside && (start < w.from || start >= w.to) {
                return;
            }
            if !lives.contains_key(name) {
                lives.insert(name.to_string(), live_name(name));
            }
            let p = &lives[name];
            if p.is_empty() {
                return;
            }
            for (i, needles) in &w.items {
                if !needles.iter().all(|n| p.contains(n.as_str())) {
                    continue;
                }
                let list = set.by_game.entry(games[*i].id.clone()).or_default();
                if list.len() < MAX_CHANNELS && !list.iter().any(|m| m.channel_id == channel) {
                    match programme_name(name, crate::rust_switch::is_on()) {
                        Some(programme) => list.push(GameMatch {
                            channel_id: channel.to_string(),
                            programme,
                        }),
                        None => set.exact = false,
                    }
                }
            }
        });
    }
    set
}

// ---- Matches from the guide itself ---------------------------------------------------------------

#[derive(Clone, Copy, PartialEq)]
enum Mode {
    Sides,
    Live,
    Race,
}

struct Rule {
    sport: &'static str,
    words: Regex,
    teams: Option<Regex>,
    mode: Mode,
    league: Option<&'static str>,
}

/// (sport, words, teams, mode, league)
type GuideSport = (
    &'static str,
    &'static str,
    Option<&'static str>,
    Mode,
    Option<&'static str>,
);

/// sports.ts GUIDE_SPORTS, in its order.
const GUIDE_SPORTS: &[GuideSport] = &[
    (
        "Cricket",
        r" (?:cricket|t20i?|t10|odi|one day international|icc|cwc|acc|asia cup|champions trophy|ipl|big bash|bbl|psl|cpl|sa20|ilt20|the hundred|test match|ranji trophy|sheffield shield|super smash|legends league|world championship of legends) ",
        None,
        Mode::Sides,
        None,
    ),
    ("Kabaddi", r" (?:kabaddi|pkl) ", None, Mode::Sides, None),
    (
        "Volleyball",
        r" (?:volleyball|vnl) ",
        None,
        Mode::Sides,
        None,
    ),
    ("Badminton", r" (?:badminton|bwf) ", None, Mode::Live, None),
    (
        "Wrestling",
        r" (?:wwe|aew|tna|njpw|smackdown|raw|wrestling) ",
        None,
        Mode::Live,
        None,
    ),
    (
        "Ice hockey",
        r" (?:nhl|ice hockey|khl) ",
        Some(
            r" (?:maple leafs|canadiens|bruins|blackhawks|penguins|oilers|flames|canucks|avalanche|lightning|capitals|islanders|flyers|sabres|senators|red wings|predators|golden knights|hurricanes|kraken|rangers|sharks|devils|stars|blues|wild|ducks|kings|jets|panthers|utah hockey club|mammoth|senators) ",
        ),
        Mode::Sides,
        Some("NHL"),
    ),
    (
        "Field hockey",
        r" (?:field hockey|hockey india league|fih|hockey) ",
        None,
        Mode::Sides,
        None,
    ),
    (
        "Basketball",
        r" (?:nba|wnba|basketball|euroleague|nbl) ",
        Some(
            r" (?:hawks|celtics|nets|hornets|bulls|cavaliers|mavericks|nuggets|pistons|warriors|rockets|pacers|clippers|lakers|grizzlies|bucks|timberwolves|pelicans|knicks|thunder|76ers|suns|trail blazers|spurs|raptors|wizards|magic|heat|jazz|kings|blazers) ",
        ),
        Mode::Sides,
        Some("NBA"),
    ),
    (
        "American football",
        r" (?:nfl|american football|college football|ncaa football) ",
        Some(
            r" (?:falcons|ravens|bills|bears|bengals|browns|cowboys|broncos|packers|texans|colts|jaguars|chiefs|raiders|chargers|rams|dolphins|vikings|patriots|saints|eagles|steelers|49ers|seahawks|buccaneers|titans|commanders|alouettes|roughriders|blue bombers|elks|argonauts|tiger cats|stampeders|redblacks|cfl|cardinals|giants|jets|panthers|lions|titans|bc lions) ",
        ),
        Mode::Sides,
        Some("NFL / CFL"),
    ),
    (
        "Baseball",
        r" (?:mlb|baseball) ",
        Some(
            r" (?:dodgers|yankees|mets|red sox|cubs|white sox|brewers|guardians|astros|braves|phillies|padres|mariners|orioles|blue jays|twins|royals|nationals|marlins|pirates|rockies|diamondbacks|giants|cardinals|rangers|tigers|reds|rays|athletics|angels) ",
        ),
        Mode::Sides,
        Some("MLB"),
    ),
    (
        "Rugby",
        r" (?:rugby|six nations|nrl|super rugby|sevens|top 14) ",
        None,
        Mode::Sides,
        None,
    ),
    (
        "Darts and snooker",
        r" (?:darts|snooker|pdc) ",
        None,
        Mode::Sides,
        None,
    ),
    (
        "Combat sports",
        r" (?:ufc|boxing|mma|fight night|one championship|bellator|pfl|bkfc) ",
        None,
        Mode::Sides,
        None,
    ),
    (
        "Football",
        r" (?:football|soccer|premier league|la ?liga|laliga|serie a|bundesliga|ligue 1|ligue1|champions league|europa league|conference league|youth league|isl|i league|fa cup|carabao cup|uefa|fifa|mls|saudi pro league|copa|super cup|durand cup|eredivisie|primeira liga) ",
        None,
        Mode::Sides,
        None,
    ),
    (
        "Tennis",
        r" (?:tennis|atp|wta|wimbledon|roland garros|davis cup) ",
        None,
        Mode::Live,
        None,
    ),
    (
        "Golf",
        r" (?:golf|pga|lpga|dp world tour|ryder cup|liv golf) ",
        None,
        Mode::Live,
        None,
    ),
    (
        "Motorsport",
        r" (?:formula 1|f1|motogp|moto2|moto3|nascar|indycar|wrc|formula e|f2) ",
        None,
        Mode::Race,
        None,
    ),
];

static RULES: LazyLock<Vec<Rule>> = LazyLock::new(|| {
    GUIDE_SPORTS
        .iter()
        .map(|(sport, words, teams, mode, league)| Rule {
            sport,
            words: Regex::new(words).unwrap(),
            teams: teams.map(|t| Regex::new(t).unwrap()),
            mode: *mode,
            league: *league,
        })
        .collect()
});

/// The union of every sport's words and team names: a programme name is kept for the guide scan
/// only when it holds some (sports.ts GUIDE_PREFILTER).
static PRE: LazyLock<Regex> = LazyLock::new(|| {
    let all: Vec<&str> = GUIDE_SPORTS
        .iter()
        .flat_map(|r| [Some(r.1), r.2])
        .flatten()
        .collect();
    Regex::new(&all.join("|")).unwrap()
});

/// Every sport the guide scan covers, once, in order (sports.ts ALL_GUIDE_SPORTS).
pub fn all_guide_sports() -> Vec<&'static str> {
    let mut out: Vec<&str> = Vec::new();
    for r in GUIDE_SPORTS {
        if !out.contains(&r.0) {
            out.push(r.0);
        }
    }
    out
}

static GUIDE_SKIP: LazyLock<Regex> = LazyLock::new(|| {
    Regex::new(
        r" (?:highlights?|hl|hls|hlts|destaques|resumen|resumo|melhores|countdown|mini|fillers?|bitesize|magic|wonder|preview|review|rewind|classics?|best of|replay|repeat|recap|reaction|extra|build up|documentary|story|stories|legends|films?|inside|magazine|studio|analysis|post match|post race|pre race|prerace|pre qualifying|weekly|news|talk|show) ",
    )
    .unwrap()
});
static RACE: LazyLock<Regex> = LazyLock::new(|| {
    Regex::new(r" (?:live|race|corrida|carrera|qualif[A-Za-z0-9_]*|sprint|grand prix|gp) ").unwrap()
});
static SIDES: LazyLock<Regex> = LazyLock::new(|| Regex::new(r" (?:v|vs|at) ").unwrap());
static SEASON: LazyLock<Regex> =
    LazyLock::new(|| Regex::new(r" (?:19|20)?([0-9]{2}) ([0-9]{2}) ").unwrap());
static CLUB_TOKEN: LazyLock<Regex> =
    LazyLock::new(|| Regex::new(r" (?:fc|afc|cf|sc|ac) ").unwrap());
static SIDES_SPLIT: LazyLock<Regex> = LazyLock::new(|| Regex::new(r" (?:v|vs|at) ").unwrap());
const MAX_AIRINGS: usize = 3;

/// `^ (?:19|20)\d\d `: an archive airing starts with a year.
fn archive(n: &str) -> bool {
    let b = n.as_bytes();
    b.len() >= 6
        && b[0] == b' '
        && ((b[1] == b'1' && b[2] == b'9') || (b[1] == b'2' && b[2] == b'0'))
        && b[3].is_ascii_digit()
        && b[4].is_ascii_digit()
        && b[5] == b' '
}

/// The UTC year of a unix time in seconds.
fn utc_year(sec: i64) -> i64 {
    civil(sec.div_euclid(86400)).0
}

/// (year, month, day) of a day number since 1970-01-01.
fn civil(days: i64) -> (i64, i64, i64) {
    let z = days + 719_468;
    let era = z.div_euclid(146_097);
    let doe = z.rem_euclid(146_097);
    let yoe = (doe - doe / 1460 + doe / 36_524 - doe / 146_096) / 365;
    let doy = doe - (365 * yoe + yoe / 4 - yoe / 100);
    let mp = (5 * doy + 2) / 153;
    let d = doy - (153 * mp + 2) / 5 + 1;
    let m = if mp < 10 { mp + 3 } else { mp - 9 };
    (yoe + era * 400 + i64::from(m <= 2), m, d)
}

/// `new Date(ms).toISOString().slice(0, 10)` for a year of four digits.
fn iso_date(ms: i64) -> String {
    let (y, m, d) = civil(ms.div_euclid(86_400_000));
    format!("{y:04}-{m:02}-{d:02}")
}

/// "13/14", "2013/14", "2013-14": a season before last year means an archive airing.
fn old_season(n: &str, now_sec: i64) -> bool {
    let Some(m) = SEASON.captures(n) else {
        return false;
    };
    let a: i64 = m[1].parse().unwrap_or(0);
    let b: i64 = m[2].parse().unwrap_or(0);
    if b != (a + 1) % 100 {
        return false;
    }
    a < utc_year(now_sec) % 100 - 1
}

fn sha1_id(text: &str) -> String {
    use sha1::{Digest, Sha1};
    let hash = Sha1::digest(text.as_bytes());
    crate::secret::b64url(&hash[..9])[..11].to_string()
}

/// The sides of a match name, in a fixed order ("" when it has none).
fn sides_key(title: &str) -> String {
    let n = CLUB_TOKEN.replace_all(&norm(title), " ").into_owned();
    let parts: Vec<&str> = SIDES_SPLIT.split(&n).collect();
    if parts.len() != 2 {
        return String::new();
    }
    let first: Vec<&str> = parts[0].trim_matches(' ').split(' ').collect();
    let first = first[first.len().saturating_sub(2)..].join(" ");
    let second: Vec<&str> = parts[1].trim_matches(' ').split(' ').take(2).collect();
    let mut pair = [first, second.join(" ")];
    pair.sort();
    pair.join("|")
}

// ---- A guide name split into title and competition (on UTF-16 units, like JS) ----------------

fn trim16(s: &[u16]) -> &[u16] {
    let start = s.iter().position(|u| !is_js_space(*u)).unwrap_or(s.len());
    let end = s
        .iter()
        .rposition(|u| !is_js_space(*u))
        .map_or(start, |e| e + 1);
    &s[start..end]
}

fn find16(s: &[u16], needle: &[u16], from: usize) -> Option<usize> {
    (from..s.len()).find(|&i| s[i..].starts_with(needle))
}

fn rfind16(s: &[u16], needle: &[u16]) -> Option<usize> {
    (0..s.len()).rev().find(|&i| s[i..].starts_with(needle))
}

fn text16(s: &[u16]) -> String {
    String::from_utf16_lossy(s)
}

fn ascii_is(u: u16, c: char) -> bool {
    u == c.to_ascii_lowercase() as u16 || u == c.to_ascii_uppercase() as u16
}

/// `name.replace(/^\s*live\s*[:\-–]?\s*/i, "")`.
fn strip_live(s: &[u16]) -> &[u16] {
    let mut i = 0;
    while i < s.len() && is_js_space(s[i]) {
        i += 1;
    }
    if s.len() < i + 4
        || !"live"
            .chars()
            .enumerate()
            .all(|(k, c)| ascii_is(s[i + k], c))
    {
        return s;
    }
    i += 4;
    while i < s.len() && is_js_space(s[i]) {
        i += 1;
    }
    if i < s.len() && matches!(s[i], 0x3a | 0x2d | 0x2013) {
        i += 1;
    }
    while i < s.len() && is_js_space(s[i]) {
        i += 1;
    }
    &s[i..]
}

/// `clean.search(/\s(?:v|vs)\.?\s/i)`.
fn search_sides(s: &[u16]) -> Option<usize> {
    (0..s.len()).find(|&p| {
        if !is_js_space(s[p]) {
            return false;
        }
        let at = |k: usize| s.get(k).copied();
        let tail = |q: usize| {
            let r = if at(q) == Some(0x2e) { q + 1 } else { q };
            at(r).is_some_and(is_js_space)
        };
        let v = at(p + 1).is_some_and(|u| ascii_is(u, 'v'));
        v && (tail(p + 2) || (at(p + 2).is_some_and(|u| ascii_is(u, 's')) && tail(p + 3)))
    })
}

/// "1st ODI: India v West Indies-One-Day International Cricket" -> title and competition.
fn split_guide_name(name: &str) -> (String, String) {
    let units: Vec<u16> = name.encode_utf16().collect();
    let clean = trim16(strip_live(&units));
    let sides = search_sides(clean);
    let dash = sides.and_then(|s| find16(clean, &[0x2d], s));
    if let Some(dash) = dash
        && dash > 0
        && dash + 3 < clean.len()
    {
        let tail = trim16(&clean[dash + 1..]);
        let letter = tail
            .iter()
            .any(|u| u8::try_from(*u).is_ok_and(|b| b.is_ascii_alphabetic()));
        let words = tail
            .split(|u| is_js_space(*u))
            .filter(|w| !w.is_empty())
            .count();
        if letter && words >= 2 {
            return (text16(trim16(&clean[..dash])), text16(tail));
        }
    }
    // The competition before the sides, ended by " - " or ": ".
    let before = match sides {
        Some(s) if s > 0 => &clean[..s],
        _ => &clean[..0],
    };
    let sep = [
        rfind16(before, &[0x20, 0x2d, 0x20]),
        rfind16(before, &[0x3a, 0x20]),
    ]
    .into_iter()
    .flatten()
    .max();
    if let Some(sep) = sep.filter(|s| *s > 2) {
        return (
            text16(trim16(&clean[sep + 2..])),
            text16(trim16(&clean[..sep])),
        );
    }
    // No sides (a tournament, a race): the name is the title.
    if sides.is_none()
        && let Some(colon) = find16(clean, &[0x3a, 0x20], 0).filter(|c| *c > 2)
    {
        return (
            text16(trim16(&clean[colon + 2..])),
            text16(trim16(&clean[..colon])),
        );
    }
    (text16(clean), "On TV".to_string())
}

// ---- The games ----------------------------------------------------------------------------------

#[derive(Clone, Debug, PartialEq)]
pub struct GuideProgramme {
    pub channel_id: String,
    pub name: String,
    pub start: i64,
    pub stop: i64,
}

/// A game found in the guide: the schedule-shaped fields, when it ends (ms) and its channels.
#[derive(Clone, Debug, PartialEq)]
pub struct GuideGame {
    pub game: Game,
    pub end: i64,
    pub channels: Vec<GameMatch>,
}

struct Titled<'a> {
    sport: &'static str,
    airings: Vec<&'a GuideProgramme>,
    live: bool,
    league: Option<&'static str>,
}

/// The matches in these programmes for `sports` (sports.ts guideGamesFrom). None: a name could not
/// be cut as JS does.
pub fn guide_games_from(
    programmes: &[GuideProgramme],
    sports: &[&str],
    now_sec: i64,
) -> Option<Vec<GuideGame>> {
    if !RULES.iter().any(|r| sports.contains(&r.sport)) {
        return Some(Vec::new());
    }
    let mut order: Vec<String> = Vec::new();
    let mut by_title: HashMap<String, Titled> = HashMap::new();
    for p in programmes {
        let n = norm(&p.name);
        if n.is_empty() || NOT_LIVE.is_match(&n) || GUIDE_SKIP.is_match(&n) || archive(&n) {
            continue;
        }
        let rule = RULES.iter().find(|r| {
            r.words.is_match(&n)
                || r.teams.as_ref().is_some_and(|t| {
                    t.find_iter(&n)
                        .map(|m| m.as_str())
                        .collect::<HashSet<_>>()
                        .len()
                        >= 2
                })
        });
        let Some(rule) = rule else { continue };
        if !sports.contains(&rule.sport) || old_season(&n, now_sec) {
            continue;
        }
        let ok = match rule.mode {
            Mode::Sides => SIDES.is_match(&n),
            Mode::Live => n.contains(" live "),
            Mode::Race => RACE.is_match(&n),
        };
        if !ok {
            continue;
        }
        let live = n.contains(" live ");
        let entry = by_title.entry(n.clone()).or_insert_with(|| {
            order.push(n.clone());
            Titled {
                sport: rule.sport,
                airings: Vec::new(),
                live,
                league: rule.league,
            }
        });
        entry.airings.push(p);
    }
    let mut out: Vec<GuideGame> = Vec::new();
    for key in &order {
        let t = &by_title[key];
        let starts: BTreeSet<i64> = t.airings.iter().map(|a| a.start).collect();
        if !t.live && starts.len() > MAX_AIRINGS {
            continue;
        }
        let first = *starts.iter().next()?;
        let at: Vec<&&GuideProgramme> = t
            .airings
            .iter()
            .filter(|a| (a.start - first).abs() <= 600)
            .collect();
        let end = at.iter().map(|a| a.stop).max()?;
        if end <= now_sec {
            continue;
        }
        let (title, competition) = split_guide_name(&at[0].name);
        let competition = match t.league {
            Some(league) if competition == "On TV" => league.to_string(),
            _ => competition,
        };
        let start_ms = first * 1000;
        // new Map(at.map(...)): a repeated channel keeps its place and takes the later programme.
        let mut channels: Vec<GameMatch> = Vec::new();
        for a in &at {
            let m = GameMatch {
                channel_id: a.channel_id.clone(),
                programme: programme_name(&a.name, crate::rust_switch::is_on())?,
            };
            match channels.iter_mut().find(|c| c.channel_id == m.channel_id) {
                Some(c) => *c = m,
                None => channels.push(m),
            }
        }
        channels.truncate(MAX_CHANNELS);
        out.push(GuideGame {
            game: Game {
                id: format!("g{}", sha1_id(&format!("{key}|{first}"))),
                league: "tv-guide".into(),
                competition,
                sport: t.sport.into(),
                date: iso_date(start_ms),
                day_ms: 0,
                start: Some(start_ms),
                title,
                home: String::new(),
                away: String::new(),
                venue: String::new(),
                status: String::new(),
                broadcast: Vec::new(),
                url: String::new(),
            },
            end: end * 1000,
            channels,
        });
    }
    Some(merge_same_match(out))
}

/// Games of the same sport with the same two sides starting within 3 hours: one game.
fn merge_same_match(mut games: Vec<GuideGame>) -> Vec<GuideGame> {
    games.sort_by_key(|g| g.game.start);
    let mut kept: Vec<(GuideGame, String)> = Vec::new();
    for g in games {
        let key = sides_key(&g.game.title);
        let twin = if key.is_empty() {
            None
        } else {
            kept.iter().position(|(k, k_key)| {
                k.game.sport == g.game.sport
                    && *k_key == key
                    && (k.game.start.unwrap_or(0) - g.game.start.unwrap_or(0)).abs() < 3 * HOUR_MS
            })
        };
        let Some(at) = twin else {
            kept.push((g, key));
            continue;
        };
        let twin = &mut kept[at].0;
        for c in g.channels {
            if twin.channels.len() < MAX_CHANNELS
                && !twin.channels.iter().any(|x| x.channel_id == c.channel_id)
            {
                twin.channels.push(c);
            }
        }
        twin.end = twin.end.max(g.end);
        if twin.game.competition == "On TV" && g.game.competition != "On TV" {
            twin.game.competition = g.game.competition;
        }
    }
    kept.into_iter().map(|(g, _)| g).collect()
}

/// Every sport's matches in the guide now (sports.ts guideGamesAll's scan): the names of a wanted
/// sport from 4 hours ago to the guide's end, never on a channel of `skip`.
pub fn guide_games_all<G: GuideWalk>(
    guide: &G,
    skip: &HashSet<String>,
    now_sec: i64,
) -> Option<Vec<GuideGame>> {
    let mut programmes: Vec<GuideProgramme> = Vec::new();
    let mut known: HashMap<String, bool> = HashMap::new();
    guide.for_each(
        now_sec - 4 * 3600,
        guide.end() + 1,
        &mut |channel, name, start, stop| {
            if skip.contains(channel) {
                return;
            }
            let is_sport = known.get(name).copied().unwrap_or_else(|| {
                let is_sport = PRE.is_match(&norm(name));
                known.insert(name.to_string(), is_sport);
                is_sport
            });
            if is_sport {
                programmes.push(GuideProgramme {
                    channel_id: channel.to_string(),
                    name: name.to_string(),
                    start,
                    stop,
                });
            }
        },
    );
    guide_games_from(&programmes, &all_guide_sports(), now_sec)
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::Value;

    fn recorded() -> Value {
        let path = portalcast_base::testing::cases().join("sports.json");
        serde_json::from_str(&std::fs::read_to_string(path).unwrap()).unwrap()
    }

    fn strings(v: &Value) -> Vec<String> {
        v.as_array()
            .unwrap()
            .iter()
            .map(|s| s.as_str().unwrap().to_string())
            .collect()
    }

    #[test]
    fn the_guide_scan_keeps_a_game_told_by_its_teams_alone() {
        struct One(i64);
        impl GuideWalk for One {
            fn row_key(&self) -> &str {
                "one"
            }
            fn end(&self) -> i64 {
                self.0 + 7200
            }
            fn for_each(&self, _: i64, _: i64, visit: &mut dyn FnMut(&str, &str, i64, i64)) {
                visit("1", "Lakers vs Celtics", self.0, self.0 + 7200);
            }
        }
        let now = 1_800_000_000;
        let games = guide_games_all(&One(now), &HashSet::new(), now).unwrap();
        assert_eq!(games.len(), 1);
    }

    #[test]
    fn a_name_cut_inside_a_character_is_shown_without_node() {
        let long = format!("{}\u{1F3CF} final", "a".repeat(159));
        assert_eq!(programme_name(&long, false), None);
        let shown = format!("{}\u{FFFD}", "a".repeat(159));
        assert_eq!(programme_name(&long, true), Some(shown));
        assert_eq!(programme_name("short", true), Some("short".into()));
    }

    #[test]
    fn norm_matches_nodes() {
        let data = recorded();
        let mut checked = 0;
        for row in data["norm"].as_array().unwrap() {
            let (input, want) = (row[0].as_str().unwrap(), row[1].as_str().unwrap());
            assert_eq!(norm(input), want, "{input:?}");
            checked += 1;
        }
        assert!(checked >= 400, "{checked}");
    }

    #[test]
    fn needles_match_nodes() {
        let data = recorded();
        let mut checked = 0;
        for row in data["needles"].as_array().unwrap() {
            let game = &row[0];
            let got = needles_of(
                game["home"].as_str().unwrap(),
                game["away"].as_str().unwrap(),
                game["title"].as_str().unwrap(),
            );
            let want = row[1].as_array().map(|_| strings(&row[1]));
            assert_eq!(got, want, "{game}");
            checked += 1;
        }
        assert!(checked >= 100, "{checked}");
    }

    #[test]
    fn programme_names_match_nodes() {
        let data = recorded();
        let (mut live, mut matched, mut hits, mut misses) = (0, 0, 0, 0);
        for row in data["liveNames"].as_array().unwrap() {
            let name = row[0].as_str().unwrap();
            assert_eq!(live_name(name), row[1].as_str().unwrap(), "{name:?}");
            live += 1;
        }
        let needle_sets: Vec<Vec<String>> = data["needleSets"]
            .as_array()
            .unwrap()
            .iter()
            .map(strings)
            .collect();
        for row in data["matches"].as_array().unwrap() {
            let (set, name) = (row[0].as_u64().unwrap() as usize, row[1].as_str().unwrap());
            let want = row[2].as_bool().unwrap();
            assert_eq!(
                programme_matches(name, &needle_sets[set]),
                want,
                "{name:?} for {:?}",
                needle_sets[set]
            );
            matched += 1;
            if want {
                hits += 1;
            } else {
                misses += 1;
            }
        }
        assert!(live >= 150, "{live}");
        assert!(
            matched >= 400 && hits >= 100 && misses >= 100,
            "{matched} {hits} {misses}"
        );
    }

    #[test]
    fn guide_matches_match_nodes() {
        let data = recorded();
        let mut checked = 0;
        for case in data["guideGames"].as_array().unwrap() {
            let programmes: Vec<GuideProgramme> = case["programmes"]
                .as_array()
                .unwrap()
                .iter()
                .map(|p| GuideProgramme {
                    channel_id: p[0].as_str().unwrap().into(),
                    name: p[1].as_str().unwrap().into(),
                    start: p[2].as_i64().unwrap(),
                    stop: p[3].as_i64().unwrap(),
                })
                .collect();
            let sports = strings(&case["sports"]);
            let sports: Vec<&str> = sports.iter().map(String::as_str).collect();
            let got =
                guide_games_from(&programmes, &sports, case["now"].as_i64().unwrap()).unwrap();
            let want = case["games"].as_array().unwrap();
            assert_eq!(got.len(), want.len(), "{}", case["name"]);
            for (g, w) in got.iter().zip(want) {
                assert_eq!(g.game.id, w["id"].as_str().unwrap());
                assert_eq!(g.game.title, w["title"].as_str().unwrap());
                assert_eq!(g.game.competition, w["competition"].as_str().unwrap());
                assert_eq!(g.game.sport, w["sport"].as_str().unwrap());
                assert_eq!(g.game.date, w["date"].as_str().unwrap());
                assert_eq!(g.game.start, w["start"].as_i64());
                assert_eq!(g.end, w["end"].as_i64().unwrap());
                let channels: Vec<(String, String)> = g
                    .channels
                    .iter()
                    .map(|c| (c.channel_id.clone(), c.programme.clone()))
                    .collect();
                let want: Vec<(String, String)> = w["channels"]
                    .as_array()
                    .unwrap()
                    .iter()
                    .map(|c| {
                        (
                            c["channelId"].as_str().unwrap().into(),
                            c["programme"].as_str().unwrap().into(),
                        )
                    })
                    .collect();
                assert_eq!(channels, want, "{}", case["name"]);
            }
            checked += 1;
        }
        assert!(checked >= 30, "{checked}");
    }
}
