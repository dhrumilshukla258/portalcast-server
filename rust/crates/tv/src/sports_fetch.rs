//! The sports schedule, fetched here instead of in Node (src/content/sports.ts `parseLeague`,
//! `fetchLeague`, `load`, `noteWanted`, `warmSports`, `refreshSports`; infra/sportsOnline.ts): one JSON
//! file per league from sporting-events.org, parsed as Node parses them, handed to `Sports`
//! (sports.rs) as the very message Node sent (`POST /sports/leagues`) through `Leagues::from_json`.
//!
//! What Node does, kept: leagues are those the admin chose and those a viewer asked for in the last
//! 3 days; one file at a time, 500 ms apart; a file that fails keeps that league's games until the next
//! load (every hour, while Sports is in use), but a league that has none yet is not loaded, and the next
//! request for it loads again; such a request waits for at most 8 s (`note_wanted`); at start (15 s after) the
//! leagues every viewer chose are loaded, so the first open of Sports never waits for the site.
//!
//! A text this cannot hold as Node does (a cut in the middle of a character pair) makes the message
//! say `exact: false`, as Node's does, and Sports is left to Node. A file with a lone surrogate
//! escape in it does not parse here and counts as a failed file; so does an answer over 5 MiB.
//! The date of a game is read as V8 reads `Date.parse("YYYY-MM-DDT00:00:00Z")` (a day up to 31 in
//! any month rolls over).

use crate::sports::{Leagues, Wanted};
use crate::sports_leagues::{league_name, sport_of, viewer_choice};
use crate::sports_match::is_js_space;
use crate::tmdb_http::{self, whole};
use crate::upstream::Upstream;
use portalcast_base::time::is_within;
use serde_json::{Value, json};
use sha1::{Digest, Sha1};
use std::collections::HashMap;
use std::path::PathBuf;
use std::sync::{Arc, Mutex, MutexGuard, PoisonError};
use std::time::Duration;
use tokio::sync::watch;

const SOURCE: &str = "https://sporting-events.org/";
const DATA_BASE: &str = "https://sporting-events.org/data/";
const MAX_LEAGUES: usize = 20;
const MAX_BYTES: usize = 5 * 1024 * 1024;
const MAX_EVENTS: usize = 3000;
const REQUEST_LIMIT: Duration = Duration::from_secs(15);
const REDIRECTS: usize = 2;
const HOUR_MS: i64 = 3_600_000;
const DAY_MS: i64 = 24 * HOUR_MS;
const KEEP_PAST_MS: i64 = DAY_MS;
const KEEP_AHEAD_MS: i64 = 120 * DAY_MS;
const IN_USE_MS: u64 = 3 * DAY_MS as u64;
const FIRST_WAIT: Duration = Duration::from_secs(8);
/// A league that failed is left alone for this long (sports.ts RETRY_FAILED_MS).
const RETRY_FAILED_MS: u64 = 5 * 60_000;
pub const FETCH_GAP: Duration = Duration::from_millis(500);
/// The skipped channels are read again after this long (sportsOnline.ts SKIPPED_MS).
const SKIPPED_MS: u64 = 30_000;
/// Sports the free schedule has no file for: their matches come from the TV guide only.
const GUIDE_ONLY: [&str; 5] = [
    "kabaddi",
    "field-hockey",
    "volleyball",
    "badminton",
    "wrestling",
];

pub use crate::upstream::Clock;

pub struct Parts {
    pub upstream: Arc<Upstream>,
    /// The database file: `users.preferences` holds each viewer's leagues.
    pub database: PathBuf,
    /// The `sportsLeagues` setting as the settings hold it.
    pub leagues: Arc<dyn Fn() -> Vec<String> + Send + Sync>,
    /// The channel ids Sports never uses (replay groups, and the names of `sportsExcludedChannels`).
    pub skip: Arc<dyn Fn() -> Vec<String> + Send + Sync>,
    /// Where the message goes (`Sports::set`).
    pub sink: Arc<dyn Fn(Leagues) + Send + Sync>,
    pub clock: Clock,
    /// Between two files of a load.
    pub gap: Duration,
}

// ── a league file ───────────────────────────────────────────────────────────────

#[derive(Clone, Debug, PartialEq)]
pub struct Game {
    pub id: String,
    pub league: String,
    pub competition: String,
    pub sport: String,
    pub date: String,
    /// Kick-off, ms; None when the source gives no time.
    pub start: Option<i64>,
    pub title: String,
    pub home: String,
    pub away: String,
    pub venue: String,
    pub status: String,
    pub broadcast: Vec<String>,
    pub url: String,
    pub day_ms: i64,
}

#[derive(Clone, Debug, PartialEq)]
pub struct League {
    pub slug: String,
    pub competition: String,
    pub sport: String,
    pub page: String,
    pub games: Vec<Game>,
    /// False when some text was cut in the middle of a character pair.
    pub exact: bool,
}

/// `Date.parse(`${date}T${time}Z`)` for date `YYYY-MM-DD` and time `HH:MM` ("00:00" for none): V8's
/// reading. A day 1-31 is valid in any month and rolls over; 24:00 is the next day's start.
pub fn parse_utc(date: &str, time: &str) -> Option<i64> {
    let digits = |s: &str| {
        s.bytes()
            .all(|b| b.is_ascii_digit())
            .then(|| s.parse::<i64>().ok())
    };
    let (year, month, day) = (
        digits(&date[0..4])??,
        digits(&date[5..7])??,
        digits(&date[8..10])??,
    );
    let (hour, minute) = (digits(&time[0..2])??, digits(&time[3..5])??);
    if !(1..=12).contains(&month) || !(1..=31).contains(&day) || hour > 24 || minute > 59 {
        return None;
    }
    if hour == 24 && minute != 0 {
        return None;
    }
    // Howard Hinnant's days-from-civil, for the first of the month.
    let y = if month <= 2 { year - 1 } else { year };
    let era = y.div_euclid(400);
    let yoe = y.rem_euclid(400);
    let mp = (month + 9) % 12;
    let doy = (153 * mp + 2) / 5;
    let doe = yoe * 365 + yoe / 4 - yoe / 100 + doy;
    let days = era * 146_097 + doe - 719_468 + (day - 1);
    Some(days * DAY_MS + (hour * 60 + minute) * 60_000)
}

/// `typeof v === "string" ? v.trim().slice(0, n) : ""`, with whether the cut left the text whole.
fn clip(v: Option<&Value>, n: usize) -> (String, bool) {
    let Some(Value::String(s)) = v else {
        return (String::new(), true);
    };
    let units: Vec<u16> = s.encode_utf16().collect();
    let start = units
        .iter()
        .position(|u| !is_js_space(*u))
        .unwrap_or(units.len());
    let end = units
        .iter()
        .rposition(|u| !is_js_space(*u))
        .map_or(start, |e| e + 1);
    let kept = &units[start..end];
    let kept = &kept[..kept.len().min(n)];
    match String::from_utf16(kept) {
        Ok(text) => (text, true),
        Err(_) => (String::from_utf16_lossy(kept), false),
    }
}

/// `${v}` for a value of the file; None for a number this cannot write as JavaScript does.
fn js_text(v: Option<&Value>) -> Option<String> {
    Some(match v {
        None => "undefined".into(),
        Some(Value::Null) => "null".into(),
        Some(Value::Bool(b)) => b.to_string(),
        Some(Value::String(s)) => s.clone(),
        Some(Value::Number(n)) => match (n.as_i64(), n.as_f64()) {
            (Some(i), _) if i.unsigned_abs() < 1 << 53 => i.to_string(),
            (_, Some(f)) => crate::catalog_page::js_number(f)?,
            _ => return None,
        },
        Some(Value::Array(items)) => {
            let parts = items.iter().map(|i| match i {
                Value::Null => Some(String::new()),
                other => js_text(Some(other)),
            });
            parts.collect::<Option<Vec<_>>>()?.join(",")
        }
        Some(Value::Object(_)) => "[object Object]".into(),
    })
}

fn sha1_of(text: &str) -> Vec<u8> {
    Sha1::digest(text.as_bytes()).to_vec()
}

fn sha1_base64url(text: &str) -> String {
    crate::secret::b64url(&sha1_of(text))
}

/// sports.ts parseLeague: one league file -> its games in the keep window. `now` in ms. None: a
/// value this cannot write as Node does (the file counts as failed).
pub fn parse_league(slug: &str, json: &Value, now: i64) -> Option<League> {
    let mut exact = true;
    let mut text = |v: Option<&Value>, n: usize| {
        let (t, ok) = clip(v, n);
        exact &= ok;
        t
    };
    let (competition, sport, page);
    {
        let c = text(json.get("competition"), 80);
        competition = if c.is_empty() { slug.to_string() } else { c };
        sport = sport_of(slug, &competition);
        page = format!("{DATA_BASE}{slug}/");
    }
    let mut games: Vec<Game> = Vec::new();
    let events = json.get("events").and_then(Value::as_array);
    for e in events.into_iter().flatten().take(MAX_EVENTS) {
        let field = |name: &str| e.as_object().and_then(|o| o.get(name));
        let date = text(field("date_utc"), 10);
        let shaped = date.len() == 10
            && date.bytes().enumerate().all(|(i, b)| {
                if i == 4 || i == 7 {
                    b == b'-'
                } else {
                    b.is_ascii_digit()
                }
            });
        if !shaped {
            continue;
        }
        let Some(day_ms) = parse_utc(&date, "00:00") else {
            continue;
        };
        let time = text(field("time_utc"), 5);
        let timed = time.len() == 5
            && time.bytes().enumerate().all(|(i, b)| {
                if i == 2 {
                    b == b':'
                } else {
                    b.is_ascii_digit()
                }
            });
        let start = if timed && time != "00:00" {
            parse_utc(&date, &time)
        } else {
            None
        };
        let at = start.unwrap_or(day_ms);
        if at + DAY_MS < now - KEEP_PAST_MS || at > now + KEEP_AHEAD_MS {
            continue;
        }
        let title = text(field("fixture"), 160);
        if title.is_empty() {
            continue;
        }
        let url = text(field("url"), 300);
        let status = text(field("status"), 20).to_lowercase();
        let matched = js_text(field("match"))?;
        let id = crate::secret::b64url(&sha1_of(&format!("{slug}|{matched}|{date}|{title}"))[..9]);
        let (city, country) = (text(field("city"), 60), text(field("country"), 60));
        let venue = [city, country]
            .into_iter()
            .filter(|s| !s.is_empty())
            .collect::<Vec<_>>()
            .join(", ");
        let status_ok =
            !status.is_empty() && status.bytes().all(|b| b.is_ascii_lowercase() || b == b' ');
        let broadcast: Vec<String> = text(field("broadcast"), 300)
            .split(',')
            .map(|b| crate::settings::js_trim(b).to_string())
            .filter(|b| !b.is_empty())
            .take(6)
            .collect();
        games.push(Game {
            id,
            league: slug.to_string(),
            competition: competition.clone(),
            sport: sport.clone(),
            date,
            start,
            title,
            home: text(field("home_team"), 80),
            away: text(field("away_team"), 80),
            venue,
            status: if status_ok { status } else { String::new() },
            broadcast,
            url: if url.starts_with(SOURCE) {
                url
            } else {
                page.clone()
            },
            day_ms,
        });
    }
    games.sort_by_key(|g| g.start.unwrap_or(g.day_ms));
    Some(League {
        slug: slug.to_string(),
        competition,
        sport,
        page,
        games,
        exact,
    })
}

/// JSON.stringify of the games, for the data version.
fn games_json(games: &[&Game]) -> String {
    let string = |s: &str| serde_json::to_string(s).unwrap_or_default();
    let list: Vec<String> = games
        .iter()
        .map(|g| {
            let start = g.start.map_or("null".to_string(), |s| s.to_string());
            let broadcast: Vec<String> = g.broadcast.iter().map(|b| string(b)).collect();
            format!(
                "{{\"id\":{},\"league\":{},\"competition\":{},\"sport\":{},\"date\":{},\"start\":{start},\"title\":{},\"home\":{},\"away\":{},\"venue\":{},\"status\":{},\"broadcast\":[{}],\"url\":{}}}",
                string(&g.id), string(&g.league), string(&g.competition), string(&g.sport), string(&g.date),
                string(&g.title), string(&g.home), string(&g.away), string(&g.venue), string(&g.status),
                broadcast.join(","), string(&g.url)
            )
        })
        .collect();
    format!("[{}]", list.join(","))
}

/// sports.ts configuredLeagues for the setting's list: lower case, valid slugs, once each, at most 20.
pub fn configured_leagues(raw: &[String]) -> Vec<String> {
    let mut seen: Vec<String> = Vec::new();
    for s in raw {
        if seen.len() >= MAX_LEAGUES {
            break;
        }
        let slug = crate::settings::js_trim(s).to_lowercase();
        let b = slug.as_bytes();
        let valid = (1..=40).contains(&b.len())
            && (b[0].is_ascii_lowercase() || b[0].is_ascii_digit())
            && b.iter()
                .all(|c| c.is_ascii_lowercase() || c.is_ascii_digit() || *c == b'-');
        if valid && !seen.contains(&slug) {
            seen.push(slug);
        }
    }
    seen
}

// ── the store ───────────────────────────────────────────────────────────────────

#[derive(Default)]
struct State {
    /// In the order each was first loaded.
    leagues: Vec<League>,
    data_version: String,
    updated_at: u64,
    last_request: u64,
    loading: bool,
    settings_changed: bool,
    /// Leagues viewers chose, and when each was last asked for.
    requested: Vec<(String, u64)>,
    /// Leagues whose file failed in the last load.
    /// The leagues the last load could not get, and when.
    failed_once: HashMap<String, u64>,
    /// The settings' leagues as last looked at (a change counts as `settingsChanged`).
    configured: Option<Vec<String>>,
    sent: String,
    skipped: Option<(u64, Vec<String>)>,
}

pub struct SportsFetch {
    upstream: Arc<Upstream>,
    database: PathBuf,
    leagues: Arc<dyn Fn() -> Vec<String> + Send + Sync>,
    skip: Arc<dyn Fn() -> Vec<String> + Send + Sync>,
    sink: Arc<dyn Fn(Leagues) + Send + Sync>,
    clock: Clock,
    gap: Duration,
    state: Mutex<State>,
    /// Counts the loads that ended.
    done: watch::Sender<u64>,
}

fn locked<T>(m: &Mutex<T>) -> MutexGuard<'_, T> {
    m.lock().unwrap_or_else(PoisonError::into_inner)
}

fn log(event: &str, detail: Value) {
    crate::log::log(json!({ "event": event, "detail": detail }));
}

impl SportsFetch {
    /// None where Sports stays with Node (`upstream::allowed`).
    pub fn new(parts: Parts, left: bool) -> Option<Arc<SportsFetch>> {
        crate::upstream::allowed(left).then(|| Arc::new(SportsFetch::make(parts)))
    }

    fn make(parts: Parts) -> SportsFetch {
        SportsFetch {
            upstream: parts.upstream,
            database: parts.database,
            leagues: parts.leagues,
            skip: parts.skip,
            sink: parts.sink,
            clock: parts.clock,
            gap: parts.gap,
            state: Mutex::default(),
            done: watch::channel(0).0,
        }
    }

    fn now(&self) -> u64 {
        (self.clock)()
    }

    fn configured(&self) -> Vec<String> {
        configured_leagues(&(self.leagues)())
    }

    /// Looks every second, loads the leagues every viewer chose 15 s after the start, then every hour.
    pub fn start(self: &Arc<Self>) {
        let me = self.clone();
        tokio::spawn(async move {
            let mut every = tokio::time::interval(Duration::from_secs(1));
            loop {
                every.tick().await;
                me.publish(false);
            }
        });
        let me = self.clone();
        tokio::spawn(async move {
            tokio::time::sleep(Duration::from_secs(15)).await;
            let choices = me.stored_choices().await;
            let summary = me.warm(&choices).await;
            log("sports_warm_up", json!(summary));
            let mut every = tokio::time::interval(Duration::from_millis(HOUR_MS as u64));
            every.tick().await;
            loop {
                every.tick().await;
                log("sports_refresh", json!(me.refresh().await));
            }
        });
    }

    /// The leagues each viewer chose, as stored.
    pub async fn stored_choices(&self) -> Vec<Vec<String>> {
        let database = self.database.clone();
        let read = tokio::task::spawn_blocking(move || {
            let conn = crate::db::open(&database).ok()?;
            let mut statement = conn.prepare("SELECT preferences FROM users").ok()?;
            let rows = statement
                .query_map([], |row| row.get::<_, Option<String>>(0))
                .ok()?;
            let all: Vec<Option<String>> = rows.filter_map(Result::ok).collect();
            Some(all)
        })
        .await;
        let rows = read.ok().flatten().unwrap_or_default();
        rows.iter()
            .filter_map(|prefs| viewer_choice(prefs.as_deref()).flatten())
            .collect()
    }

    /// sports.ts warmSports: these leagues count as asked for now, and are loaded.
    pub async fn warm(self: &Arc<Self>, choices: &[Vec<String>]) -> String {
        let now = self.now();
        {
            let mut state = locked(&self.state);
            for slug in choices.iter().flatten() {
                Self::request(&mut state, slug, now);
            }
        }
        if self.wanted_leagues().is_empty() {
            return "no leagues".into();
        }
        locked(&self.state).last_request = now;
        self.load_once().await;
        let state = locked(&self.state);
        format!(
            "{} leagues, {} games",
            state.leagues.len(),
            state.leagues.iter().map(|l| l.games.len()).sum::<usize>()
        )
    }

    fn request(state: &mut State, slug: &str, now: u64) {
        match state.requested.iter_mut().find(|(s, _)| s == slug) {
            Some(entry) => entry.1 = now,
            None => state.requested.push((slug.to_string(), now)),
        }
    }

    /// sports.ts wantedLeagues: the admin's leagues and those asked for in the last 3 days.
    fn wanted_leagues(&self) -> Vec<String> {
        let configured = self.configured();
        self.wanted_of(&mut locked(&self.state), configured)
    }

    fn wanted_of(&self, state: &mut State, configured: Vec<String>) -> Vec<String> {
        let now = self.now();
        state
            .requested
            .retain(|(_, at)| now.saturating_sub(*at) <= IN_USE_MS);
        let mut out = configured;
        for (slug, _) in &state.requested {
            if !out.contains(slug) {
                out.push(slug.clone());
            }
        }
        out
    }

    /// sports.ts refreshSports (the hourly job): loads only while Sports is in use.
    pub async fn refresh(self: &Arc<Self>) -> String {
        let (last, now) = (locked(&self.state).last_request, self.now());
        if last == 0 || now.saturating_sub(last) > IN_USE_MS {
            return "skipped (Sports not opened lately)".into();
        }
        self.load_once().await;
        "loaded".into()
    }

    /// sports.ts noteWanted: Sports is in use, these leagues are asked for; waits for a load (at most
    /// 8 s) when none was made, a setting changed, or one of them is missing.
    pub async fn note_wanted(self: &Arc<Self>, slugs: &[String]) {
        let now = self.now();
        let must_load = {
            let mut state = locked(&self.state);
            state.last_request = now;
            for slug in slugs {
                Self::request(&mut state, slug, now);
            }
            state.updated_at == 0
                || state.settings_changed
                || slugs.iter().any(|s| {
                    // One that just failed is left alone for a while.
                    let failed = state.failed_once.get(s);
                    !state.leagues.iter().any(|l| l.slug == *s)
                        && !failed.is_some_and(|at| is_within(now, *at, RETRY_FAILED_MS))
                })
        };
        if must_load {
            let _ = tokio::time::timeout(FIRST_WAIT, self.load_once()).await;
        }
    }

    /// The setting `sportsLeagues` was saved (`publish` sees that by itself, within a second).
    #[cfg(test)]
    pub fn settings_changed(&self) {
        locked(&self.state).settings_changed = true;
    }

    /// sports.ts loadOnce: one load at a time; the caller returns when it ended.
    async fn load_once(self: &Arc<Self>) {
        // Listened for under the lock that says a load runs: its end cannot be another load's.
        let (start, mut ended) = {
            let mut state = locked(&self.state);
            let start = !std::mem::replace(&mut state.loading, true);
            (start, self.done.subscribe())
        };
        if start {
            let me = self.clone();
            tokio::spawn(async move {
                // Asked for while a load ran: one more pass for them (a loop, not a call of itself).
                loop {
                    me.load().await;
                    let configured = me.configured();
                    // One lock from the look to the end: a league asked for in between would wait for nothing.
                    let mut state = locked(&me.state);
                    let wanted = me.wanted_of(&mut state, configured);
                    let more = wanted.iter().any(|s| {
                        !state.leagues.iter().any(|l| l.slug == *s)
                            && !state.failed_once.contains_key(s)
                    });
                    if !more {
                        state.loading = false;
                        me.done.send_modify(|n| *n += 1);
                        break;
                    }
                }
            });
        }
        let _ = ended.changed().await;
    }

    /// sports.ts load: every wanted league's file, one at a time, `gap` apart.
    async fn load(&self) {
        let slugs = self.wanted_leagues();
        {
            let mut state = locked(&self.state);
            state.settings_changed = false;
            state.failed_once.clear();
        }
        for (i, slug) in slugs.iter().enumerate() {
            if i > 0 {
                tokio::time::sleep(self.gap).await;
            }
            match self.fetch_league(slug).await {
                Ok(league) => {
                    let mut state = locked(&self.state);
                    match state.leagues.iter_mut().find(|l| l.slug == *slug) {
                        Some(held) => *held = league,
                        None => state.leagues.push(league),
                    }
                }
                Err(why) => {
                    let at = self.now();
                    locked(&self.state).failed_once.insert(slug.clone(), at);
                    log(
                        "sports_league_failed",
                        json!({ "league": slug, "error": why }),
                    );
                }
            }
        }
        let mut state = locked(&self.state);
        state.leagues.retain(|l| slugs.contains(&l.slug));
        let all: Vec<&Game> = state.leagues.iter().flat_map(|l| l.games.iter()).collect();
        let version = sha1_base64url(&games_json(&all));
        if version != state.data_version {
            state.data_version = version;
        }
        state.updated_at = self.now();
    }

    /// sports.ts fetchLeague. Err: why not, with no address in it.
    async fn fetch_league(&self, slug: &str) -> Result<League, String> {
        if GUIDE_ONLY.contains(&slug) {
            return Ok(League {
                slug: slug.into(),
                competition: league_name(slug),
                sport: sport_of(slug, ""),
                page: SOURCE.into(),
                games: Vec::new(),
                exact: true,
            });
        }
        let url = format!("{DATA_BASE}{slug}.json");
        let headers = [
            ("accept", "application/json"),
            ("user-agent", tmdb_http::AGENT),
        ];
        let read = async {
            let got = tmdb_http::open(&self.upstream, &url, &headers, REDIRECTS).await?;
            if !got.status.is_success() {
                return Err(format!("status {}", got.status.as_u16()));
            }
            whole(got, MAX_BYTES).await.map_err(String::from)
        };
        let body = tokio::time::timeout(REQUEST_LIMIT, read)
            .await
            .map_err(|_| "no answer in time".to_string())??;
        let json: Value = serde_json::from_str(&String::from_utf8_lossy(&body))
            .map_err(|_| "not a fixtures file")?;
        if !json.get("events").is_some_and(Value::is_array) {
            return Err("not a fixtures file".into());
        }
        parse_league(slug, &json, self.now() as i64)
            .ok_or_else(|| "a value this cannot read".to_string())
    }

    // ── what Sports is given ──

    /// sportsOnline.ts sportsStamp.
    fn stamp(state: &State, configured: &[String], skip: &[String]) -> String {
        let leagues: Vec<String> = state
            .leagues
            .iter()
            .map(|l| format!("{}:{}:{}", l.slug, l.competition, l.games.len()))
            .collect();
        format!(
            "{}|{}|{}|{}|{}:{}|{}",
            state.updated_at,
            state.data_version,
            state.settings_changed,
            configured.join(","),
            skip.len(),
            sha1_base64url(&skip.join(",")),
            leagues.join(",")
        )
    }

    /// sportsOnline.ts sportsMessage.
    fn message(state: &State, configured: &[String], skip: &[String]) -> Value {
        // Without Node a half character stays the replacement sign `clip` made of it.
        let exact = crate::rust_switch::is_on() || state.leagues.iter().all(|l| l.exact);
        let leagues: Vec<Value> = state
            .leagues
            .iter()
            .map(|l| {
                let games: Vec<Value> = l
                    .games
                    .iter()
                    .map(|g| {
                        json!({
                            "id": g.id, "league": g.league, "competition": g.competition, "sport": g.sport,
                            "date": g.date, "start": g.start, "title": g.title, "home": g.home, "away": g.away,
                            "venue": g.venue, "status": g.status, "broadcast": g.broadcast, "url": g.url,
                            "dayMs": g.day_ms,
                        })
                    })
                    .collect();
                json!({ "slug": l.slug, "competition": l.competition, "sport": l.sport, "page": l.page, "games": games })
            })
            .collect();
        json!({
            "exact": exact,
            "updatedAt": state.updated_at,
            "settingsChanged": state.settings_changed,
            "dataVersion": state.data_version,
            "configured": configured,
            "skip": skip,
            "leagues": leagues,
        })
    }

    /// Gives `Sports` the leagues as they are now, when they differ from the last it was given. While
    /// a load runs nothing is given, unless `force`. True when it was given them.
    pub fn publish(&self, force: bool) -> bool {
        let configured = self.configured();
        let now = self.now();
        let need_skip = {
            let mut state = locked(&self.state);
            if state.loading && !force {
                return false;
            }
            if state.configured.as_ref().is_some_and(|c| *c != configured) {
                state.settings_changed = true;
            }
            state.configured = Some(configured.clone());
            force
                || state
                    .skipped
                    .as_ref()
                    .is_none_or(|(at, _)| now.saturating_sub(*at) >= SKIPPED_MS)
        };
        if need_skip {
            let mut ids = (self.skip)();
            ids.sort_by(|a, b| a.encode_utf16().cmp(b.encode_utf16()));
            locked(&self.state).skipped = Some((now, ids));
        }
        let mut state = locked(&self.state);
        let skip = state
            .skipped
            .as_ref()
            .map(|(_, ids)| ids.clone())
            .unwrap_or_default();
        let stamp = Self::stamp(&state, &configured, &skip);
        if stamp == state.sent {
            return false;
        }
        let message = Self::message(&state, &configured, &skip);
        let Some(leagues) = Leagues::from_json(&message) else {
            state.sent.clear();
            log("sports_message_unreadable", Value::Null);
            return false;
        };
        (self.sink)(leagues);
        state.sent = stamp;
        true
    }
}

impl Wanted for Arc<SportsFetch> {
    async fn wanted(&self, slugs: &[String]) {
        self.note_wanted(slugs).await;
        self.publish(true);
    }

    fn touch(&self, slugs: Vec<String>) {
        let me = self.clone();
        tokio::spawn(async move { me.wanted(&slugs).await });
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn cases() -> Value {
        serde_json::from_str(include_str!("../../../tests/cases/online-lists.json")).unwrap()
    }

    #[test]
    fn dates_read_as_v8_reads_them() {
        let all = cases();
        let dates = all["dates"].as_array().unwrap();
        let mut valid = 0;
        for d in dates {
            let (date, time) = (d[0].as_str().unwrap(), d[1].as_str().unwrap());
            assert_eq!(parse_utc(date, time), d[2].as_i64(), "{date} {time}");
            valid += usize::from(!d[2].is_null());
        }
        assert!(dates.len() > 1000 && valid > 500, "{} {valid}", dates.len());
    }

    #[test]
    fn the_premier_league_file_gives_node_s_games() {
        let all = cases();
        let now = all["sports"]["main"]["now"].as_i64().unwrap();
        let file = &all["sports"]["files"]["premier-league"];
        let league = parse_league("premier-league", file, now).unwrap();
        let sent = all["sports"]["main"]["message"]["leagues"]
            .as_array()
            .unwrap()
            .iter()
            .find(|l| l["slug"] == "premier-league")
            .unwrap();
        assert_eq!(league.games.len(), sent["games"].as_array().unwrap().len());
        assert!(league.exact);
        let ids: Vec<&str> = league.games.iter().map(|g| g.id.as_str()).collect();
        let want: Vec<&str> = sent["games"]
            .as_array()
            .unwrap()
            .iter()
            .map(|g| g["id"].as_str().unwrap())
            .collect();
        let mut a = ids.clone();
        let mut b = want.clone();
        a.sort_unstable();
        b.sort_unstable();
        assert_eq!(a, b);
    }

    #[test]
    fn a_text_cut_inside_a_character_is_not_exact() {
        let all = cases();
        let now = all["sports"]["main"]["now"].as_i64().unwrap() + 1000;
        let cut = &all["sports"]["cut"];
        let league = parse_league("ipl", &cut["file"], now).unwrap();
        assert_eq!(league.exact, cut["exact"].as_bool().unwrap());
        let ids: Vec<&str> = league.games.iter().map(|g| g.id.as_str()).collect();
        let want: Vec<&str> = cut["ids"]
            .as_array()
            .unwrap()
            .iter()
            .map(|i| i.as_str().unwrap())
            .collect();
        assert_eq!(ids, want);
    }

    #[test]
    fn leagues_are_read_as_node_reads_them() {
        let raw: Vec<String> = [
            " Premier-League ",
            "cricket",
            "PREMIER-LEAGUE",
            "bad slug",
            "tennis",
        ]
        .iter()
        .map(|s| s.to_string())
        .collect();
        assert_eq!(
            configured_leagues(&raw),
            ["premier-league", "cricket", "tennis"]
        );
    }
}

/// The fetch loop against stand-in sites on this machine, with a clock moved by hand.
#[cfg(test)]
mod fetch_tests {
    use super::*;
    use crate::tmdb_http::stand_in_with;
    use crate::upstream::Limits;
    use portalcast_net::testing::sites::Stub;
    use std::sync::atomic::{AtomicU64, AtomicUsize, Ordering};

    const T0: u64 = 1_797_940_800_000;
    const DAY: u64 = 86_400_000;
    const PAGE: &str = "sporting-events.org/data/premier-league.json";

    struct Rig {
        fetch: Arc<SportsFetch>,
        stub: Arc<Stub>,
        clock: Arc<AtomicU64>,
        given: Arc<AtomicUsize>,
    }

    fn file() -> Value {
        let event = json!({ "fixture": "A v B", "date_utc": "2026-12-25", "time_utc": "15:00", "match": 1 });
        json!({ "text": json!({ "competition": "Premier League", "events": [event] }).to_string() })
    }

    async fn rig() -> Rig {
        let (stub, port) = Stub::start().await;
        stub.show(json!({ PAGE: file() }));
        let limits = Limits {
            first_byte: Duration::from_millis(800),
            silent: Duration::from_millis(800),
            ..crate::tmdb_http::LIMITS
        };
        let clock = Arc::new(AtomicU64::new(T0));
        let (c, given) = (clock.clone(), Arc::new(AtomicUsize::new(0)));
        let g = given.clone();
        let fetch = SportsFetch::make(Parts {
            upstream: stand_in_with(port, &["sporting-events.org"], limits),
            database: PathBuf::from("no-such-file.sqlite"),
            leagues: Arc::new(Vec::new),
            skip: Arc::new(Vec::new),
            sink: Arc::new(move |_| {
                g.fetch_add(1, Ordering::SeqCst);
            }),
            clock: Arc::new(move || c.load(Ordering::SeqCst)),
            gap: Duration::ZERO,
        });
        Rig {
            fetch: Arc::new(fetch),
            stub,
            clock,
            given,
        }
    }

    fn slugs() -> Vec<String> {
        vec!["premier-league".to_string()]
    }

    #[tokio::test]
    async fn a_good_file_is_loaded_once_for_many_askers_and_given_to_sports() {
        let r = rig().await;
        let asks: Vec<_> = (0..10)
            .map(|_| {
                let f = r.fetch.clone();
                tokio::spawn(async move { f.note_wanted(&slugs()).await })
            })
            .collect();
        for a in asks {
            a.await.unwrap();
        }
        assert_eq!(r.stub.times(PAGE), 1);
        assert!(r.fetch.publish(true));
        assert_eq!(r.given.load(Ordering::SeqCst), 1);
        // Nothing new: nothing given again, nothing asked again.
        assert!(!r.fetch.publish(false));
        r.fetch.note_wanted(&slugs()).await;
        assert_eq!(r.stub.times(PAGE), 1);
        let held = locked(&r.fetch.state);
        assert_eq!(held.leagues[0].games.len(), 1);
    }

    #[tokio::test]
    async fn bad_answers_give_no_league_and_are_asked_once() {
        for (name, page) in [
            (
                "429 with Retry-After",
                json!({ "status": 429, "text": "x", "headers": { "retry-after": "1" } }),
            ),
            ("429 without", json!({ "status": 429, "text": "x" })),
            ("cut off", json!({ "frame": "none" })),
            ("never answers", json!({ "wait": 5000, "text": "{}" })),
            ("too large", json!({ "n": MAX_BYTES + 1 })),
            ("not fixtures", json!({ "text": "{\"events\": 5}" })),
        ] {
            let r = rig().await;
            r.stub.show(json!({ PAGE: page }));
            r.fetch.note_wanted(&slugs()).await;
            // Asked for again: the file that just failed is not fetched for every visit.
            r.fetch.note_wanted(&slugs()).await;
            assert_eq!(r.stub.times(PAGE), 1, "{name}");
            assert!(locked(&r.fetch.state).leagues.is_empty(), "{name}");
            // Five minutes on, a visit asks again.
            r.clock.store(T0 + RETRY_FAILED_MS, Ordering::SeqCst);
            r.fetch.note_wanted(&slugs()).await;
            assert_eq!(r.stub.times(PAGE), 2, "{name}");
        }
    }

    #[tokio::test]
    async fn a_changed_setting_loads_again_and_the_hourly_job_waits_for_use() {
        let r = rig().await;
        r.fetch.note_wanted(&slugs()).await;
        r.fetch.settings_changed();
        r.fetch.note_wanted(&slugs()).await;
        assert_eq!(r.stub.times(PAGE), 2);
        // Four days on, nobody has opened Sports: the hourly job loads nothing.
        r.clock.store(T0 + 4 * DAY, Ordering::SeqCst);
        assert!(r.fetch.refresh().await.starts_with("skipped"));
        assert_eq!(r.stub.times(PAGE), 2);
        // Opened a day ago: it loads.
        r.clock.store(T0 + DAY, Ordering::SeqCst);
        assert_eq!(r.fetch.refresh().await, "loaded");
        assert_eq!(r.stub.times(PAGE), 3);
    }

    #[tokio::test]
    async fn nothing_is_fetched_when_left_to_node() {
        let r = rig().await;
        let parts = Parts {
            upstream: r.fetch.upstream.clone(),
            database: PathBuf::from("x"),
            leagues: Arc::new(Vec::new),
            skip: Arc::new(Vec::new),
            sink: Arc::new(|_| {}),
            clock: Arc::new(|| T0),
            gap: Duration::ZERO,
        };
        assert!(SportsFetch::new(parts, true).is_none());
        assert_eq!(r.stub.times(PAGE), 0);
    }
}
