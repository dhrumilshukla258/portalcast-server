//! GET /api/v2/sports: the whole answer of Node's routes/sports.ts + content/sports.ts
//! `sportsAnswer`, from the leagues Node sends (`POST /sports/leagues`, one message with every
//! loaded league's games, infra/sportsOnline.ts) and the TV guide (guide.rs, through
//! `GuideWalk`). rust/tests/cases/sports.json is recorded from Node's own functions.
//!
//! Node keeps fetching and parsing the league files (hourly, while Sports is in use). Rust tells
//! it which leagues are wanted (`Wanted`): at most every 10 minutes per league while it has them,
//! and at once, waiting, when a league has not been loaded (Node's first request waited up to 8 s
//! for its file). Matches of the games to the guide are kept per guide, data version and hour, as
//! Node keeps them.
//!
//! Left to Node (None): before the first message, a message whose text Rust cannot hold exactly
//! (`exact` false), a guide name cut in the middle of a character pair, and what the caller leaves.

use crate::sports_leagues::sport_of;
use crate::sports_match::{
    DAY_MS, Game, GameMatch, GuideGame, GuideWalk, HOUR_MS, MatchSet, guide_games_all, match_games,
    needles_of, programme_matches,
};
use serde_json::Value;
use std::collections::{HashMap, HashSet};
use std::future::Future;
use std::sync::{Arc, Mutex, PoisonError, RwLock};

const PATH: &str = "/api/v2/sports";
const SOURCE: &str = "https://sporting-events.org/";
/// How long a league stays "asked for" at Node: a request now and then keeps it.
const TOUCH_EVERY_MS: i64 = 10 * 60_000;
/// sports.ts DEFAULT_DAYS and MAX_DAYS.
pub const DEFAULT_DAYS: i64 = 30;
pub const MAX_DAYS: i64 = 45;
/// A league with nothing in the window still shows its next games.
const NEXT_PER_EMPTY_LEAGUE: usize = 3;

// ---- The request ------------------------------------------------------------------------------

/// What GET /api/v2/sports asks.
#[derive(Clone, Debug, PartialEq)]
pub struct Asked {
    pub days: i64,
}

impl Asked {
    /// The request, when it is one this reads as hapi and the route do. Only `days` is read; a
    /// repeated one is a list to hapi and goes to Node.
    pub fn read(path: &str, query: Option<&str>) -> Option<Asked> {
        if path != PATH {
            return None;
        }
        let mut days: Option<String> = None;
        if let Some(query) = query {
            for pair in query.split('&') {
                let (key, value) = pair.split_once('=')?;
                let (key, value) = (
                    crate::catalog_route::decoded(key)?,
                    crate::catalog_route::decoded(value)?,
                );
                if key == "days" && days.replace(value).is_some() {
                    return None;
                }
            }
        }
        Some(Asked {
            days: days.map_or(DEFAULT_DAYS, |d| parse_days(&d)),
        })
    }
}

/// `Number(text)` as JS reads a string.
fn js_number(text: &str) -> f64 {
    static DECIMAL: std::sync::LazyLock<regex::Regex> = std::sync::LazyLock::new(|| {
        regex::Regex::new(r"^[+-]?(?:Infinity|(?:[0-9]+\.?[0-9]*|\.[0-9]+)(?:[eE][+-]?[0-9]+)?)$")
            .unwrap()
    });
    let t = crate::settings::js_trim(text);
    if t.is_empty() {
        return 0.0;
    }
    let radix = match t.get(..2) {
        Some("0x" | "0X") => Some(16),
        Some("0o" | "0O") => Some(8),
        Some("0b" | "0B") => Some(2),
        _ => None,
    };
    if let Some(radix) = radix {
        let digits = &t[2..];
        if digits.is_empty() {
            return f64::NAN;
        }
        let mut n = 0.0;
        for c in digits.chars() {
            match c.to_digit(radix) {
                Some(d) => n = n * f64::from(radix) + f64::from(d),
                None => return f64::NAN,
            }
        }
        return n;
    }
    if !DECIMAL.is_match(t) {
        return f64::NAN;
    }
    let (sign, body) = match t.as_bytes()[0] {
        b'-' => (-1.0, &t[1..]),
        b'+' => (1.0, &t[1..]),
        _ => (1.0, t),
    };
    if body == "Infinity" {
        return sign * f64::INFINITY;
    }
    sign * body.parse::<f64>().unwrap_or(f64::NAN)
}

/// sports.ts parseDays.
pub fn parse_days(text: &str) -> i64 {
    let n = js_number(text).floor();
    if n.is_finite() && n >= 1.0 {
        n.min(MAX_DAYS as f64) as i64
    } else {
        DEFAULT_DAYS
    }
}

// ---- What Node sends ------------------------------------------------------------------------------

pub struct League {
    pub slug: String,
    pub competition: String,
    pub sport: String,
    pub page: String,
    pub games: Vec<Game>,
}

/// The message of infra/sportsOnline.ts.
pub struct Leagues {
    /// False when some text could not be sent as Rust holds text (a lone surrogate): Node answers.
    pub exact: bool,
    /// When the leagues were last loaded, ms; 0: never.
    pub updated_at: i64,
    /// The admin changed the leagues since the last load: a request waits for a load.
    pub settings_changed: bool,
    pub data_version: String,
    /// The admin's leagues.
    pub configured: Vec<String>,
    /// Channels Sports never uses.
    pub skip: HashSet<String>,
    skip_key: String,
    leagues: Vec<League>,
    by_slug: HashMap<String, usize>,
}

fn text(v: &Value, key: &str) -> Option<String> {
    v.get(key)?.as_str().map(String::from)
}

fn list(v: &Value, key: &str) -> Option<Vec<String>> {
    v.get(key)?
        .as_array()?
        .iter()
        .map(|s| s.as_str().map(String::from))
        .collect()
}

fn game_of(v: &Value) -> Option<Game> {
    Some(Game {
        id: text(v, "id")?,
        league: text(v, "league")?,
        competition: text(v, "competition")?,
        sport: text(v, "sport")?,
        date: text(v, "date")?,
        day_ms: whole(v.get("dayMs")?)?,
        start: match v.get("start")? {
            Value::Null => None,
            n => Some(whole(n)?),
        },
        title: text(v, "title")?,
        home: text(v, "home")?,
        away: text(v, "away")?,
        venue: text(v, "venue")?,
        status: text(v, "status")?,
        broadcast: list(v, "broadcast")?,
        url: text(v, "url")?,
    })
}

/// A whole number of milliseconds.
fn whole(v: &Value) -> Option<i64> {
    let n = v.as_f64()?;
    (n.fract() == 0.0 && n.abs() < 9.0e15).then_some(n as i64)
}

impl Leagues {
    /// The message of infra/sportsOnline.ts. None: not that.
    pub fn from_json(v: &Value) -> Option<Leagues> {
        let mut leagues = Vec::new();
        for l in v.get("leagues")?.as_array()? {
            leagues.push(League {
                slug: text(l, "slug")?,
                competition: text(l, "competition")?,
                sport: text(l, "sport")?,
                page: text(l, "page")?,
                games: l
                    .get("games")?
                    .as_array()?
                    .iter()
                    .map(game_of)
                    .collect::<Option<Vec<_>>>()?,
            });
        }
        let mut skip_ids = list(v, "skip")?;
        skip_ids.sort();
        let skip_key = skip_ids.join("\u{1}");
        Some(Leagues {
            exact: v.get("exact")?.as_bool()?,
            updated_at: whole(v.get("updatedAt")?)?,
            settings_changed: v.get("settingsChanged")?.as_bool()?,
            data_version: text(v, "dataVersion")?,
            configured: list(v, "configured")?,
            skip: skip_ids.into_iter().collect(),
            skip_key,
            by_slug: leagues
                .iter()
                .enumerate()
                .map(|(i, l)| (l.slug.clone(), i))
                .collect(),
            leagues,
        })
    }

    fn get(&self, slug: &str) -> Option<&League> {
        self.by_slug.get(slug).map(|i| &self.leagues[*i])
    }

    /// Every loaded league's games, in the order Node keeps its leagues.
    fn all_games(&self) -> Vec<&Game> {
        self.leagues.iter().flat_map(|l| l.games.iter()).collect()
    }

    /// The leagues a request is about: the viewer's choice, else the admin's.
    pub fn slugs_for(&self, chosen: Option<&[String]>) -> Vec<String> {
        match chosen {
            Some(c) if !c.is_empty() => c.to_vec(),
            _ => self.configured.clone(),
        }
    }

    /// The admin's leagues (the `defaults` of /api/v2/sports/leagues).
    pub fn configured(&self) -> &[String] {
        &self.configured
    }
}

// ---- Asking Node ----------------------------------------------------------------------------------

/// What Rust asks of Node (`/__front/sports/wanted` over node_calls.rs).
pub trait Wanted {
    /// These leagues are wanted now: Node loads those it has not, answering when they are loaded or
    /// after 8 s, and has sent the leagues again by then. A failed call is a plain return.
    fn wanted(&self, slugs: &[String]) -> impl Future<Output = ()> + Send;
    /// The same without waiting (keeps the leagues in use at Node); spawn it, do not wait for it.
    fn touch(&self, slugs: Vec<String>);
}

#[derive(Default)]
struct Told {
    slugs: HashMap<String, i64>,
    any: i64,
}

// ---- The answer -----------------------------------------------------------------------------------

#[derive(Debug)]
pub struct Outcome {
    pub json: String,
    /// The Cache-Control of the answer (no-store while the leagues are still loading).
    pub cache_control: &'static str,
}

/// What was made last, under its key.
type Kept<T> = Mutex<Option<(String, Arc<T>)>>;

#[derive(Default)]
pub struct Sports {
    leagues: RwLock<Option<Arc<Leagues>>>,
    matches: Kept<MatchSet>,
    guide_games: Kept<Option<Vec<GuideGame>>>,
    told: Mutex<Told>,
    /// When Sports was asked for last, in ms; 0: not since the start.
    asked_at: std::sync::atomic::AtomicI64,
}

fn lock<T>(m: &Mutex<T>) -> std::sync::MutexGuard<'_, T> {
    m.lock().unwrap_or_else(PoisonError::into_inner)
}

/// How long a game of this sport shows "Live" after its kick-off.
fn length_ms(sport: &str) -> i64 {
    match sport {
        "Football" | "Rugby" | "Motorsport" => 2 * HOUR_MS,
        "Basketball" | "Ice hockey" => 5 * HOUR_MS / 2,
        "American football" => 7 * HOUR_MS / 2,
        "Cricket" => 8 * HOUR_MS,
        _ => 3 * HOUR_MS,
    }
}

fn string(s: &str) -> Option<String> {
    serde_json::to_string(s).ok()
}

fn channels_json(list: &[GameMatch]) -> Option<String> {
    let items: Option<Vec<String>> = list
        .iter()
        .map(|m| {
            Some(format!(
                r#"{{"channelId":{},"programme":{}}}"#,
                string(&m.channel_id)?,
                string(&m.programme)?
            ))
        })
        .collect();
    Some(format!("[{}]", items?.join(",")))
}

/// The fields of a game, in the order Node's object has them, without the braces.
fn fields_json(g: &Game) -> Option<String> {
    let broadcast: Option<Vec<String>> = g.broadcast.iter().map(|b| string(b)).collect();
    let start = g.start.map_or("null".to_string(), |s| s.to_string());
    Some(format!(
        r#""id":{},"league":{},"competition":{},"sport":{},"date":{},"start":{start},"title":{},"home":{},"away":{},"venue":{},"status":{},"broadcast":[{}],"url":{}"#,
        string(&g.id)?,
        string(&g.league)?,
        string(&g.competition)?,
        string(&g.sport)?,
        string(&g.date)?,
        string(&g.title)?,
        string(&g.home)?,
        string(&g.away)?,
        string(&g.venue)?,
        string(&g.status)?,
        broadcast?.join(","),
        string(&g.url)?,
    ))
}

impl Sports {
    /// The leagues Node sent last (control.rs `POST /sports/leagues`).
    pub fn set(&self, leagues: Leagues) {
        *self.leagues.write().unwrap_or_else(PoisonError::into_inner) = Some(Arc::new(leagues));
    }

    /// The latest message; None until Node has sent one.
    pub fn current(&self) -> Option<Arc<Leagues>> {
        self.leagues
            .read()
            .unwrap_or_else(PoisonError::into_inner)
            .clone()
    }

    /// Makes the hour's games ahead of the first viewer, for a day after the start or the last time
    /// someone looked: it takes seconds over a big guide.
    pub fn warm<G: GuideWalk>(&self, guide: &G, now_ms: i64) {
        use std::sync::atomic::Ordering::Relaxed;
        // A start counts as a look.
        let _ = self.asked_at.compare_exchange(0, now_ms, Relaxed, Relaxed);
        if now_ms - self.asked_at.load(Relaxed) > 24 * HOUR_MS {
            return;
        }
        if let Some(leagues) = self.current().filter(|l| l.exact && l.updated_at != 0) {
            self.matches_for(&leagues, guide, now_ms);
            self.guide_games(&leagues, guide, now_ms);
        }
    }

    /// Which leagues are due to be told to Node (not told in the last 10 minutes), marking them.
    /// None: nothing is due.
    fn due(&self, slugs: &[String], now_ms: i64) -> Option<Vec<String>> {
        let mut told = lock(&self.told);
        let due: Vec<String> = slugs
            .iter()
            .filter(|s| {
                told.slugs
                    .get(*s)
                    .is_none_or(|at| now_ms - at >= TOUCH_EVERY_MS)
            })
            .cloned()
            .collect();
        if due.is_empty() && now_ms - told.any < TOUCH_EVERY_MS {
            return None;
        }
        for s in &due {
            told.slugs.insert(s.clone(), now_ms);
        }
        told.any = now_ms;
        Some(due)
    }

    /// GET /api/v2/sports for the viewer's leagues (`chosen`: their choice, cleaned; None: the
    /// admin's), `days` ahead (`Asked::days`), at `now_ms`. `guide` None: Node has no guide to
    /// read (no stored guide, or an older than 12 h); a guide Rust cannot read is left to Node by
    /// the caller, not passed as None.
    pub async fn answer<G: GuideWalk, W: Wanted>(
        &self,
        days: i64,
        chosen: Option<&[String]>,
        guide: Option<&G>,
        wanted: &W,
        now_ms: i64,
    ) -> Option<Outcome> {
        self.asked_at
            .store(now_ms, std::sync::atomic::Ordering::Relaxed);
        let mut leagues = self.current()?;
        if !leagues.exact {
            return None;
        }
        let slugs = leagues.slugs_for(chosen);
        if leagues.updated_at == 0
            || leagues.settings_changed
            || slugs.iter().any(|s| leagues.get(s).is_none())
        {
            self.due(&slugs, now_ms);
            wanted.wanted(&slugs).await;
            leagues = self.current()?;
            if !leagues.exact {
                return None;
            }
        } else if let Some(due) = self.due(&slugs, now_ms) {
            wanted.touch(due);
        }
        self.build(&leagues, &slugs, days, guide, now_ms)
    }

    /// The matches of every loaded game to the guide, for this guide, data and hour.
    fn matches_for<G: GuideWalk>(
        &self,
        leagues: &Leagues,
        guide: &G,
        now_ms: i64,
    ) -> Arc<MatchSet> {
        let key = format!(
            "{}:{}:{}:{}",
            guide.row_key(),
            leagues.data_version,
            now_ms.div_euclid(HOUR_MS),
            leagues.skip_key
        );
        let mut slot = lock(&self.matches);
        if let Some((have, set)) = slot.as_ref()
            && *have == key
        {
            return set.clone();
        }
        let set = Arc::new(match_games(
            guide,
            &leagues.all_games(),
            &leagues.skip,
            now_ms.div_euclid(1000),
        ));
        *slot = Some((key, set.clone()));
        set
    }

    /// Every sport's matches in the guide, for this guide and hour.
    fn guide_games<G: GuideWalk>(
        &self,
        leagues: &Leagues,
        guide: &G,
        now_ms: i64,
    ) -> Arc<Option<Vec<GuideGame>>> {
        let key = format!(
            "{}:{}:{}",
            guide.row_key(),
            now_ms.div_euclid(HOUR_MS),
            leagues.skip_key
        );
        let mut slot = lock(&self.guide_games);
        if let Some((have, games)) = slot.as_ref()
            && *have == key
        {
            return games.clone();
        }
        let games = Arc::new(guide_games_all(
            guide,
            &leagues.skip,
            now_ms.div_euclid(1000),
        ));
        *slot = Some((key, games.clone()));
        games
    }

    fn build<G: GuideWalk>(
        &self,
        leagues: &Leagues,
        slugs: &[String],
        days: i64,
        guide: Option<&G>,
        now: i64,
    ) -> Option<Outcome> {
        let from = now - 6 * HOUR_MS;
        let to = now + days * DAY_MS;
        let upcoming = |g: &Game| {
            g.status != "completed"
                && g.status != "finished"
                // A date-only game stays listed for its whole UTC day.
                && match g.start {
                    Some(s) => s >= from,
                    None => g.day_ms + DAY_MS > now,
                }
        };
        let mut games: Vec<&Game> = Vec::new();
        for s in slugs {
            if let Some(l) = leagues.get(s) {
                games.extend(l.games.iter().filter(|g| upcoming(g) && g.sort_key() < to));
            }
        }
        // A league with nothing in the window: its next few games.
        let shown: HashSet<&str> = games.iter().map(|g| g.league.as_str()).collect();
        for s in slugs {
            if shown.contains(s.as_str()) {
                continue;
            }
            if let Some(l) = leagues.get(s) {
                games.extend(
                    l.games
                        .iter()
                        .filter(|g| upcoming(g))
                        .take(NEXT_PER_EMPTY_LEAGUE),
                );
            }
        }
        let (matches, from_guide, guide_ok) = match guide {
            None => (
                Arc::new(MatchSet {
                    by_game: HashMap::new(),
                    exact: true,
                }),
                Vec::new(),
                false,
            ),
            Some(guide) => {
                let matches = self.matches_for(leagues, guide, now);
                let all = self.guide_games(leagues, guide, now);
                let sports: Vec<String> = {
                    let mut out: Vec<String> = Vec::new();
                    for s in slugs {
                        let sport = sport_of(s, "");
                        if !out.contains(&sport) {
                            out.push(sport);
                        }
                    }
                    out
                };
                let all = (*all).as_ref()?;
                let wanted: Vec<&GuideGame> = all
                    .iter()
                    .filter(|g| sports.contains(&g.game.sport) && g.game.start.unwrap_or(0) < to)
                    .collect();
                (matches, wanted.into_iter().cloned().collect(), true)
            }
        };
        if !matches.exact {
            return None;
        }
        // The same match in both: one game, the schedule's, with the guide's channels when its own
        // strict match found none.
        let mut extra: HashMap<&str, &[GameMatch]> = HashMap::new();
        let mut kept: Vec<&GuideGame> = Vec::new();
        for gg in &from_guide {
            let twin = games.iter().find(|g| {
                needles_of(&g.home, &g.away, &g.title).is_some_and(|needles| {
                    g.sport == gg.game.sport
                        && g.start
                            .is_none_or(|s| (s - gg.game.start.unwrap_or(0)).abs() < 6 * HOUR_MS)
                        && programme_matches(&gg.game.title, &needles)
                })
            });
            match twin {
                None => kept.push(gg),
                Some(twin) => {
                    if matches.by_game.get(&twin.id).is_none_or(Vec::is_empty) {
                        extra.insert(twin.id.as_str(), &gg.channels);
                    }
                }
            }
        }
        let mut items: Vec<(i64, String)> = Vec::new();
        for g in &games {
            let own = matches.by_game.get(&g.id).filter(|m| !m.is_empty());
            let channels = own.map_or_else(
                || extra.get(g.id.as_str()).copied().unwrap_or(&[]),
                Vec::as_slice,
            );
            let live = g
                .start
                .is_some_and(|s| now >= s && now < s + length_ms(&g.sport));
            items.push((
                g.sort_key(),
                format!(
                    "{{{},\"live\":{live},\"channels\":{}}}",
                    fields_json(g)?,
                    channels_json(channels)?
                ),
            ));
        }
        for gg in kept {
            let start = gg.game.start.unwrap_or(0);
            let live = now >= start && now < gg.end;
            items.push((
                start,
                format!(
                    "{{{},\"channels\":{},\"live\":{live}}}",
                    fields_json(&gg.game)?,
                    channels_json(&gg.channels)?
                ),
            ));
        }
        items.sort_by_key(|i| i.0);
        let mut known = Vec::new();
        for s in slugs {
            if let Some(l) = leagues.get(s) {
                known.push(format!(
                    r#"{{"id":{},"name":{},"sport":{},"url":{}}}"#,
                    string(&l.slug)?,
                    string(&l.competition)?,
                    string(&l.sport)?,
                    string(&l.page)?
                ));
            }
        }
        let loading = leagues.updated_at == 0;
        let json = format!(
            r#"{{"source":{{"name":"sporting-events.org","url":"{SOURCE}"}},"updatedAt":{},"loading":{loading},"guide":{guide_ok},"leagues":[{}],"games":[{}]}}"#,
            if loading {
                "null".to_string()
            } else {
                leagues.updated_at.to_string()
            },
            known.join(","),
            items.into_iter().map(|i| i.1).collect::<Vec<_>>().join(","),
        );
        let cache_control = if loading {
            "no-store"
        } else {
            "private, max-age=120, must-revalidate"
        };
        Some(Outcome {
            json,
            cache_control,
        })
    }

    /// GET /api/v2/sports/leagues for a viewer (`chosen`: their cleaned choice, or None).
    pub fn leagues_answer(&self, chosen: Option<&[String]>) -> Option<String> {
        let leagues = self.current()?;
        crate::sports_leagues::leagues_body(chosen, leagues.configured())
    }
}

/// The TV guide of guide.rs, walked as Sports needs.
impl GuideWalk for crate::guide::Guide {
    fn row_key(&self) -> &str {
        crate::guide::Guide::row_key(self)
    }

    fn end(&self) -> i64 {
        i64::from(crate::guide::Guide::end(self))
    }

    fn for_each(&self, from: i64, to: i64, visit: &mut dyn FnMut(&str, &str, i64, i64)) {
        crate::guide::Guide::for_each(
            self,
            from.max(0) as u64,
            to.max(0) as u64,
            |channel, name, start, stop| {
                visit(channel, name, i64::from(start), i64::from(stop));
            },
        );
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::atomic::{AtomicBool, Ordering};

    fn recorded() -> Value {
        let path =
            std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("rust/tests/cases/sports.json");
        serde_json::from_str(&std::fs::read_to_string(path).unwrap()).unwrap()
    }

    fn recorded_answers() -> Value {
        let path = std::path::Path::new(env!("CARGO_MANIFEST_DIR"))
            .join("rust/tests/cases/sports-answers.json");
        serde_json::from_str(&std::fs::read_to_string(path).unwrap()).unwrap()
    }

    /// (name, start, stop)
    type Programme = (String, i64, i64);

    /// A guide made of recorded programmes.
    struct TestGuide {
        key: String,
        end: i64,
        channels: Vec<(String, Vec<Programme>)>,
    }

    impl TestGuide {
        fn read(v: &Value) -> TestGuide {
            TestGuide {
                key: v["rowKey"].as_str().unwrap().into(),
                end: v["end"].as_i64().unwrap(),
                channels: v["channels"]
                    .as_array()
                    .unwrap()
                    .iter()
                    .map(|c| {
                        (
                            c[0].as_str().unwrap().to_string(),
                            c[1].as_array()
                                .unwrap()
                                .iter()
                                .map(|p| {
                                    (
                                        p[0].as_str().unwrap().to_string(),
                                        p[1].as_i64().unwrap(),
                                        p[2].as_i64().unwrap(),
                                    )
                                })
                                .collect(),
                        )
                    })
                    .collect(),
            }
        }
    }

    impl GuideWalk for TestGuide {
        fn row_key(&self) -> &str {
            &self.key
        }
        fn end(&self) -> i64 {
            self.end
        }
        fn for_each(&self, from: i64, to: i64, visit: &mut dyn FnMut(&str, &str, i64, i64)) {
            for (id, list) in &self.channels {
                for (name, start, stop) in list {
                    if *stop > from && *start < to {
                        visit(id, name, *start, *stop);
                    }
                }
            }
        }
    }

    /// Node: when Rust asks for leagues, it has loaded them and sends the leagues again.
    struct Node<'a> {
        sports: &'a Sports,
        after: Value,
        asked: AtomicBool,
    }

    impl Wanted for Node<'_> {
        fn wanted(&self, _slugs: &[String]) -> impl Future<Output = ()> + Send {
            self.asked.store(true, Ordering::SeqCst);
            self.sports.set(Leagues::from_json(&self.after).unwrap());
            async {}
        }
        fn touch(&self, _slugs: Vec<String>) {}
    }

    #[test]
    fn days_are_read_as_nodes_do() {
        let days = |q: Option<&str>| Asked::read(PATH, q).map(|a| a.days);
        assert_eq!(days(None), Some(30));
        assert_eq!(days(Some("days=7")), Some(7));
        assert_eq!(days(Some("days=7.9")), Some(7));
        assert_eq!(days(Some("days=100")), Some(45));
        assert_eq!(days(Some("days=0")), Some(30));
        assert_eq!(days(Some("days=-3")), Some(30));
        assert_eq!(days(Some("days=")), Some(30));
        assert_eq!(days(Some("days=abc")), Some(30));
        assert_eq!(days(Some("days=0x10")), Some(16));
        assert_eq!(days(Some("days=1e1")), Some(10));
        assert_eq!(days(Some("days=%20%209%20")), Some(9));
        assert_eq!(days(Some("days=Infinity")), Some(30));
        assert_eq!(days(Some("days=1_0")), Some(30));
        assert_eq!(days(Some("other=1&days=3")), Some(3));
        assert_eq!(days(Some("days=3&days=4")), None);
        assert_eq!(days(Some("days")), None);
        assert_eq!(days(Some("days=%zz")), None);
        assert_eq!(Asked::read("/api/v2/sports/leagues", None), None);
        let data = recorded();
        let mut checked = 0;
        for row in data["days"].as_array().unwrap() {
            assert_eq!(
                parse_days(row[0].as_str().unwrap()),
                row[1].as_i64().unwrap(),
                "{}",
                row[0]
            );
            checked += 1;
        }
        assert!(checked >= 30, "{checked}");
    }

    #[tokio::test]
    async fn answers_match_nodes_route() {
        let answers = recorded_answers();
        // A message's leagues are kept once in the pool.
        let messages: Vec<Value> = answers["messages"]
            .as_array()
            .unwrap()
            .iter()
            .map(|m| {
                let mut m = m.clone();
                m["leagues"] = answers["pool"][m["leagues"].as_u64().unwrap() as usize].clone();
                m
            })
            .collect();
        let guides: Vec<Option<TestGuide>> = answers["guides"]
            .as_array()
            .unwrap()
            .iter()
            .map(|g| (!g.is_null()).then(|| TestGuide::read(g)))
            .collect();
        let sports = Sports::default();
        assert!(sports.current().is_none());
        let mut answered = 0;
        let mut guided = 0;
        for case in answers["cases"].as_array().unwrap() {
            let name = case["name"].as_str().unwrap();
            sports.set(
                Leagues::from_json(&messages[case["before"].as_u64().unwrap() as usize])
                    .expect(name),
            );
            let node = Node {
                sports: &sports,
                after: messages[case["after"].as_u64().unwrap() as usize].clone(),
                asked: AtomicBool::new(false),
            };
            let url = case["url"].as_str().unwrap();
            let (path, query) = url
                .split_once('?')
                .map_or((url, None), |(p, q)| (p, Some(q)));
            let asked = Asked::read(path, query).expect(name);
            let chosen =
                crate::sports_leagues::viewer_choice(case["preferences"].as_str()).expect(name);
            let guide = case["guide"]
                .as_u64()
                .and_then(|i| guides[i as usize].as_ref());
            let waits = case["waits"].as_bool().unwrap();
            let outcome = sports
                .answer(
                    asked.days,
                    chosen.as_deref(),
                    guide,
                    &node,
                    case["now"].as_i64().unwrap(),
                )
                .await
                .expect(name);
            assert_eq!(
                node.asked.load(Ordering::SeqCst),
                waits,
                "{name}: asked Node"
            );
            assert_eq!(outcome.json, case["body"].as_str().unwrap(), "{name}");
            assert_eq!(
                outcome.cache_control,
                case["cacheControl"].as_str().unwrap(),
                "{name}"
            );
            answered += 1;
            if guide.is_some() {
                guided += 1;
            }
        }
        assert!(answered >= 30, "{answered}");
        assert!(guided >= 15, "{guided}");
        assert_eq!(answered, answers["cases"].as_array().unwrap().len());
    }

    #[test]
    fn nothing_is_answered_before_the_first_message() {
        let sports = Sports::default();
        assert!(sports.leagues_answer(None).is_none());
    }
}
