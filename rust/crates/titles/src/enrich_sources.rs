#![allow(dead_code)] // wired by the lead
//! The other sources a title is filled in from: OMDb for Rotten Tomatoes and Metacritic scores
//! (src/content/omdb.ts), TVmaze for series TMDB does not know (tvmaze.ts and metaEnrichment.ts
//! enrichFromTvmaze) and IMDb's daily ratings file (imdbRatings.ts). Also `Web`, all that enrichment asks of
//! the internet, and `Online`, the real one. rust/tests/cases/enrich-run.json is recorded from Node.
//!
//! The OMDb keys and the TMDB token stay in `Online`: the work here knows a key by its place ("key 2").
//!
//! Not as Node, on purpose:
//! - TVmaze that gave no answer says nothing about a series: it is asked again next time, and after
//!   `NO_ANSWER_LIMIT` in a row no more in this pass. Node keeps "not found" for good, or the show without
//!   its cast.
//! - OMDb that is not there is asked for the next titles too, with longer and longer pauses. Node ends its part at
//!   the first one.
//! - A ratings file without a single line is no file. A rating that is the same is not written again.

use crate::enrich_run::{NO_ANSWER_LIMIT, NOT_FOUND, Run, Trouble, set_config};
use crate::list_source::{Pace, RealPace};
use crate::list_store;
use crate::match_rules::{get, js_number, list, norm_name, to_number, truthy, truthy_text};
use crate::settings::js_trim;
use crate::time::{is_within, sequelize_date};
use crate::title_clean::{compile, exact};
use crate::tmdb_http::{self, Key, Said, Tmdb, component};
use crate::upstream::Upstream;
use flate2::write::MultiGzDecoder;
use http_body_util::BodyExt;
use hyper::header;
use portalcast_base::refused_keys;
use regex::Regex;
use rusqlite::{OptionalExtension, TransactionBehavior, params};
use serde_json::Value;
use std::collections::HashSet;
use std::future::Future;
use std::io::Write;
use std::sync::{Arc, LazyLock};
use std::time::Duration;

// ── what is asked ──────────────────────────────────────────────────────────────

/// What a source other than TMDB answered.
#[derive(Clone, Debug, PartialEq)]
pub enum Got {
    Json(Value),
    /// Another status than success. OMDb's that says what is wrong with the key comes as `Json`.
    Refused(u16),
    /// A success whose body is not JSON.
    Unreadable,
    /// No connection, or too slow.
    NoAnswer,
}

/// Takes a file as it comes, part by part; an error ends the download.
pub type Take<'a> = &'a mut (dyn FnMut(&[u8]) -> Result<(), String> + Send);

/// All that enrichment asks of the internet, and its clock. One request per call, none is sent twice.
pub trait Web: Pace {
    /// `path` with its query, below TMDB's /3.
    fn tmdb(&self, path: &str) -> impl Future<Output = Said> + Send;
    /// Without a key TMDB is never asked, and waiting for it is of no use.
    fn has_tmdb_key(&self) -> bool {
        true
    }
    fn omdb_keys(&self) -> usize;
    /// The title `imdb_id`, with the key at place `key` (from 0).
    fn omdb(&self, key: usize, imdb_id: &str) -> impl Future<Output = Got> + Send;
    fn tvmaze(&self, path: &str) -> impl Future<Output = Got> + Send;
    /// IMDb's title.ratings.tsv.gz, packed as it is.
    fn ratings_file(&self, take: Take<'_>) -> impl Future<Output = Result<(), String>> + Send;
}

/// omdb.ts and tvmaze.ts: `timeout: 10000`.
const GET_LIMIT: Duration = Duration::from_secs(10);
/// The most a JSON answer is let to be, and the ratings file (8 MB in 2026).
const JSON_MAX: usize = 4 * 1024 * 1024;
const FILE_MAX: usize = 256 * 1024 * 1024;

/// The internet. No Debug: it holds the keys.
pub struct Online {
    upstream: Arc<Upstream>,
    tmdb: Tmdb,
    tmdb_key: Option<Key>,
    omdb_keys: Vec<String>,
}

impl Online {
    /// `upstream`: online_lists.rs `outbound`.
    pub fn new(upstream: Arc<Upstream>, tmdb_key: Option<Key>, omdb_keys: &[String]) -> Online {
        Online {
            tmdb: Tmdb::new(upstream.clone()),
            upstream,
            tmdb_key,
            omdb_keys: omdb_keys.to_vec(),
        }
    }

    /// `what` is for the log, the address is not: a key may be in it.
    async fn json(&self, what: &'static str, url: &str) -> Got {
        let headers = [
            ("accept", "application/json, text/plain, */*"),
            ("user-agent", tmdb_http::AGENT),
        ];
        let read = async {
            let got = tmdb_http::open(&self.upstream, url, &headers, tmdb_http::REDIRECTS).await?;
            if !got.status.is_success() {
                let status = got.status.as_u16();
                if what != OMDB {
                    return Ok(Got::Refused(status));
                }
                // The same status for a used-up limit and for an invalid key: the body tells.
                let body = tmdb_http::whole(got, JSON_MAX).await.unwrap_or_default();
                let answer = serde_json::from_slice::<Value>(&body).ok();
                let answer = answer.filter(|answer| key_trouble(answer).is_some());
                return Ok(answer.map_or(Got::Refused(status), Got::Json));
            }
            let body = tmdb_http::whole(got, JSON_MAX).await?;
            let json = serde_json::from_str(&String::from_utf8_lossy(&body));
            Ok::<_, String>(json.map_or(Got::Unreadable, Got::Json))
        };
        let why = match tokio::time::timeout(GET_LIMIT, read).await {
            Ok(Ok(got)) => return got,
            Ok(Err(why)) => why,
            Err(_) => "no answer in time".to_string(),
        };
        crate::log(serde_json::json!({
            "event": "enrich_request_failed", "source": what, "error": why
        }));
        Got::NoAnswer
    }
}

impl Pace for Online {
    fn now_ms(&self) -> u64 {
        RealPace.now_ms()
    }

    async fn wait(&self, ms: u64) {
        RealPace.wait(ms).await;
    }
}

impl Web for Online {
    async fn tmdb(&self, path: &str) -> Said {
        self.tmdb.ask(self.tmdb_key.as_ref(), path).await
    }

    fn has_tmdb_key(&self) -> bool {
        self.tmdb_key.is_some()
    }

    fn omdb_keys(&self) -> usize {
        self.omdb_keys.len()
    }

    async fn omdb(&self, key: usize, imdb_id: &str) -> Got {
        let Some(key) = self.omdb_keys.get(key) else {
            return Got::NoAnswer;
        };
        let (id, sent) = (component(imdb_id), component(key));
        let url = format!("https://www.omdbapi.com/?i={id}&apikey={sent}");
        let got = self.json(OMDB, &url).await;
        if let Got::Json(answer) = &got {
            let is_refused = key_trouble(answer) == Some(KeyTrouble::Invalid);
            refused_keys::note(OMDB, key, is_refused);
        }
        got
    }

    async fn tvmaze(&self, path: &str) -> Got {
        self.json("tvmaze", &format!("https://api.tvmaze.com{path}"))
            .await
    }

    async fn ratings_file(&self, take: Take<'_>) -> Result<(), String> {
        const FILE: &str = "https://datasets.imdbws.com/title.ratings.tsv.gz";
        let headers = [("accept", "*/*"), ("user-agent", tmdb_http::AGENT)];
        let got = tmdb_http::open(&self.upstream, FILE, &headers, tmdb_http::REDIRECTS).await?;
        if !got.status.is_success() {
            return Err(format!("status {}", got.status.as_u16()));
        }
        if got.headers.contains_key(header::CONTENT_ENCODING) {
            return Err("packed a second time".into());
        }
        let mut body = got.body;
        let mut read = 0;
        // A body that stands still ends by itself (upstream.rs `Limits::silent`).
        while let Some(frame) = body.frame().await {
            let frame = frame.map_err(|_| "it broke off")?;
            let Ok(part) = frame.into_data() else {
                continue;
            };
            read += part.len();
            if read > FILE_MAX {
                return Err("too large".into());
            }
            take(&part)?;
        }
        Ok(())
    }
}

/// What a source's part of a pass did.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct Filled {
    /// Titles asked for, those a clear answer came for, and those that got something.
    pub looked: usize,
    pub answered: usize,
    pub filled: usize,
    /// Left alone: a name or an answer the rules do not read exactly.
    pub odd: usize,
    /// The source is away or refuses: the rest waits for the next pass.
    pub stopped: bool,
}

// ── OMDb ───────────────────────────────────────────────────────────────────────

/// Also the name refused_keys.rs knows it by.
pub const OMDB: &str = "omdb";
const OMDB_AGAIN_MS: u64 = 90 * 24 * 60 * 60 * 1000;
const OMDB_PAUSE_MS: u64 = 200;
/// Titles in a row OMDb gave no answer for at all, after which it is asked no more in this pass.
const OMDB_MISSES: u32 = 5;
/// Answers in a row that say nothing of their title, after which OMDb is asked for `OMDB_KNOWN`.
const OMDB_UNCLEAR: u32 = 10;
/// A title OMDb has: without a clear answer for that one either, it is out of order.
const OMDB_KNOWN: &str = "tt0111161";

/// `^\d{1,3}%$`.
fn is_percent(text: &str) -> bool {
    text.strip_suffix('%')
        .is_some_and(|n| (1..=3).contains(&n.len()) && n.bytes().all(|b| b.is_ascii_digit()))
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum KeyTrouble {
    Limit,
    Invalid,
}

/// omdb.ts omdbKeyTrouble: what OMDb's own text says is wrong with the key.
fn key_trouble(answer: &Value) -> Option<KeyTrouble> {
    if answer["Response"] != "False" {
        return None;
    }
    let error = answer["Error"].as_str()?.to_ascii_lowercase();
    if error.contains("limit") {
        return Some(KeyTrouble::Limit);
    }
    error.contains("key").then_some(KeyTrouble::Invalid)
}

/// omdb.ts isOmdbAnswer: OMDb has the title, or says that it has not. Anything else ("Error getting data.", a page)
/// says nothing about it.
fn is_answer(answer: &Value) -> bool {
    if answer["Response"] == "True" {
        return true;
    }
    let error = answer["Error"].as_str().unwrap_or_default();
    let error = error.to_ascii_lowercase();
    answer["Response"] == "False"
        && ["not found", "incorrect imdb id", "invalid imdb id"]
            .iter()
            .any(|known| error.contains(known))
}

/// The log's line for a key that is done for this pass: its place and why, never the key or OMDb's text.
fn key_line(key: usize, trouble: Option<KeyTrouble>, status: u16) -> Value {
    let (event, error) = match trouble {
        Some(KeyTrouble::Invalid) => (
            "omdb_key_invalid",
            "OMDb does not accept it: correct or remove it in the settings".to_string(),
        ),
        Some(KeyTrouble::Limit) => ("omdb_key_refused", "daily limit used up".to_string()),
        None => (
            "omdb_key_refused",
            format!("status {status}, no reason given"),
        ),
    };
    serde_json::json!({ "event": event, "key": key + 1, "error": error })
}

/// omdb.ts enrichFromOmdb: each key for up to `Run::omdb_a_key` titles, or until it is refused, then the
/// next: never checked first, then those checked 90 days ago, newest year first. A title without a clear answer is
/// not marked, and asked for again in the next pass.
pub(crate) async fn omdb<W: Web>(x: &Run<'_, W>) -> Result<Filled, Trouble> {
    let mut done = Filled::default();
    let (keys, a_key) = (x.web.omdb_keys(), x.omdb_a_key);
    if keys == 0 || a_key == 0 {
        return Ok(done);
    }
    let before = sequelize_date(x.web.now_ms().saturating_sub(OMDB_AGAIN_MS));
    let most = i64::try_from(a_key.saturating_mul(keys as u64)).unwrap_or(i64::MAX);
    let titles: Vec<String> = x.with_db(|c| {
        c.prepare_cached(
            "SELECT imdbId FROM content_meta
             WHERE (omdbCheckedAt IS NULL OR omdbCheckedAt < ?1) AND imdbId IS NOT NULL AND isRepresentative = 1
             ORDER BY omdbCheckedAt ASC, year DESC, imdbVotes DESC LIMIT ?2",
        )?
        .query_map(params![before, most], |r| r.get(0))?
        .collect()
    })?;
    let (mut key, mut used, mut unclear, mut misses) = (0, 0, 0, 0);
    'titles: for imdb_id in titles {
        let answer = loop {
            if key >= keys {
                done.stopped = true;
                break 'titles;
            }
            if used >= a_key {
                (key, used) = (key + 1, 0);
                continue;
            }
            used += 1;
            let got = x.web.omdb(key, &imdb_id).await;
            if got == Got::NoAnswer {
                misses += 1;
                if misses == OMDB_MISSES {
                    done.stopped = true;
                    break 'titles;
                }
                // About a minute in all: a short failure does not cost the day's titles.
                x.web.rest(OMDB_PAUSE_MS << (2 * misses)).await;
                continue 'titles;
            }
            misses = 0;
            let line = match got {
                Got::Json(answer) if key_trouble(&answer).is_some() => {
                    key_line(key, key_trouble(&answer), 200)
                }
                Got::Json(answer) if is_answer(&answer) => break Some(answer),
                Got::Json(_) | Got::Unreadable | Got::NoAnswer => break None,
                Got::Refused(status) => key_line(key, None, status),
            };
            crate::log(line);
            (key, used) = (key + 1, 0);
        };
        done.looked += 1;
        let Some(answer) = answer else {
            unclear += 1;
            if unclear >= OMDB_UNCLEAR {
                // Such titles come first in every pass: they must not end it when only they are the trouble.
                used += 1;
                let known = x.web.omdb(key, OMDB_KNOWN).await;
                if !matches!(&known, Got::Json(answer) if is_answer(answer)) {
                    crate::log(
                        serde_json::json!({ "event": "omdb_out_of_order", "titles_without_answer": unclear }),
                    );
                    done.stopped = true;
                    break;
                }
                unclear = 0;
            }
            x.web.wait(OMDB_PAUSE_MS).await;
            continue;
        };
        done.answered += 1;
        unclear = 0;
        let mut ratings = answer["Ratings"].as_array().into_iter().flatten();
        let tomatoes = ratings
            .find(|r| r["Source"] == "Rotten Tomatoes")
            .and_then(|r| r["Value"].as_str())
            .filter(|v| is_percent(v));
        let metascore = to_number(&answer["Metascore"]).filter(|n| *n > 0.0 && *n <= 100.0);
        let now = sequelize_date(x.web.now_ms());
        // The title's other copies have the same IMDb id.
        x.with_db(|c| {
            c.prepare_cached(
                "UPDATE content_meta SET omdbCheckedAt = ?2, updatedAt = ?2, rtRating = COALESCE(?3, rtRating), metascore = COALESCE(?4, metascore)
                 WHERE imdbId = ?1",
            )?
            .execute(params![imdb_id, now, tomatoes, metascore])
        })?;
        done.filled += usize::from(tomatoes.is_some() || metascore.is_some());
        x.web.wait(OMDB_PAUSE_MS).await;
    }
    Ok(done)
}

// ── TVmaze ─────────────────────────────────────────────────────────────────────

/// 20 calls in 10 s with a margin.
const TVMAZE_GAP_MS: u64 = 550;
/// After "too many requests".
const TVMAZE_REST_MS: u64 = 10_000;

/// tvmaze.ts TvmazeShow, what is used of it.
#[derive(Clone, Debug, PartialEq)]
struct Show {
    /// As TVmaze writes it.
    id: String,
    summary: Option<String>,
    cast: Option<String>,
    creators: Option<String>,
    poster: Option<String>,
    rating: Option<f64>,
}

enum Search {
    Found(Show),
    None,
    NoAnswer,
}

/// How long until the next question may go. A clock that was set back costs one gap, not the whole step.
fn still_to_wait(last: u64, now: u64) -> u64 {
    (last + TVMAZE_GAP_MS)
        .saturating_sub(now)
        .min(TVMAZE_GAP_MS)
}

struct Tvmaze<'a, W> {
    web: &'a W,
    /// When the last question went.
    last: Option<u64>,
}

impl<W: Web> Tvmaze<'_, W> {
    async fn ask(&mut self, path: &str) -> Said {
        if let Some(last) = self.last {
            let early = still_to_wait(last, self.web.now_ms());
            if early > 0 {
                self.web.wait(early).await;
            }
        }
        self.last = Some(self.web.now_ms());
        match self.web.tvmaze(path).await {
            Got::Json(json) => Said::Json(json),
            Got::Refused(404) => Said::Missing,
            Got::Refused(429) => {
                self.web.wait(TVMAZE_REST_MS).await;
                Said::NoAnswer
            }
            Got::Refused(_) | Got::Unreadable | Got::NoAnswer => Said::NoAnswer,
        }
    }

    /// tvmaze.ts findTvmazeShow: only a show of exactly this name, and only when it is the one there is, or
    /// its channel or year is ours. None (the outer one): a value this does not read as Node does.
    async fn find(&mut self, title: &str, year: f64, channel: Option<&str>) -> Option<Search> {
        static TAIL: LazyLock<Regex> =
            LazyLock::new(|| compile(r"\s*(?:S\d{1,2}|Season\s*\d+.*)$", true));
        let short = TAIL.replacen(title, 1, "");
        let short = js_trim(&short);
        if short.encode_utf16().count() < 2 {
            return Some(Search::None);
        }
        let path = format!("/search/shows?q={}", component(short));
        let results = match self.ask(&path).await {
            Said::Json(Value::Array(results)) => results,
            Said::Missing => return Some(Search::None),
            Said::Json(_) | Said::NoAnswer => return Some(Search::NoAnswer),
        };
        let want = norm_name(short);
        let mut same = Vec::new();
        for show in results.iter().map(|r| get(r, "show")) {
            if truthy(show)
                && norm_name(&truthy_text(get(show, "name"))?.unwrap_or_default()) == want
            {
                same.push(show);
            }
        }
        let Some(show) = pick(&same, year, channel)? else {
            return Some(Search::None);
        };
        let id = truthy_text(get(show, "id"))?.unwrap_or_default();
        if id.is_empty() || !id.bytes().all(|b| b.is_ascii_digit()) {
            return None;
        }
        let full = match self
            .ask(&format!("/shows/{id}?embed[]=cast&embed[]=crew"))
            .await
        {
            Said::Json(full) if full.is_object() => full,
            Said::Missing => Value::Null,
            Said::Json(_) | Said::NoAnswer => return Some(Search::NoAnswer),
        };
        Some(Search::Found(show_of(show, &full, id)?))
    }
}

/// `Number(String(show.premiered || "").slice(0, 4)) || null`.
fn premiere(show: &Value) -> Option<Option<f64>> {
    let date = truthy_text(get(show, "premiered"))?.unwrap_or_default();
    let year: String = date.chars().take(4).collect();
    Some(known(js_number(&year)?))
}

/// `n || null`.
fn known(n: f64) -> Option<f64> {
    (n != 0.0 && !n.is_nan()).then_some(n)
}

/// tvmaze.ts channelNorm: "Star TV India" is "star".
fn channel_key(name: &str) -> String {
    static EXTRA: LazyLock<Regex> = LazyLock::new(|| compile(r"\b(tv|channel|india|hd)\b", false));
    let name = norm_name(name);
    let left = EXTRA.replace_all(&name, " ");
    left.split_whitespace().collect()
}

fn channel_name(show: &Value) -> Option<Option<String>> {
    let network = get(show, "network");
    let on = if truthy(network) {
        network
    } else {
        get(show, "webChannel")
    };
    truthy_text(get(on, "name"))
}

/// Which of the shows of our name is ours; `year` 0 or NaN: not known.
fn pick<'a>(same: &[&'a Value], year: f64, channel: Option<&str>) -> Option<Option<&'a Value>> {
    let ours = known(year);
    if let [only] = same {
        // One that began after our year cannot be what we have.
        let is_later = matches!((ours, premiere(only)?), (Some(y), Some(began)) if began > y + 1.0);
        return Some((!is_later).then_some(*only));
    }
    for show in same {
        if let (Some(ours), Some(theirs)) = (channel, channel_name(show)?)
            && channel_key(&theirs) == channel_key(ours)
        {
            return Some(Some(*show));
        }
        if matches!((ours, premiere(show)?), (Some(y), Some(began)) if (began - y).abs() <= 1.0) {
            return Some(Some(*show));
        }
    }
    Some(None)
}

/// tvmaze.ts plain: "<p>Text <b>bold</b></p>" is "Text bold".
fn plain(html: &str) -> Option<String> {
    static TAG: LazyLock<Regex> = LazyLock::new(|| compile(r"<[^>]+>", false));
    static SPACES: LazyLock<Regex> = LazyLock::new(|| compile(r"\s+", false));
    let text = TAG
        .replace_all(html, " ")
        .replace("&amp;", "&")
        .replace("&quot;", "\"")
        .replace("&#39;", "'");
    let text = SPACES.replace_all(&text, " ");
    let text = js_trim(&text);
    (!text.is_empty()).then(|| text.to_string())
}

fn show_of(show: &Value, full: &Value, id: String) -> Option<Show> {
    let embedded = get(full, "_embedded");
    let names = |people: Vec<&Value>| -> Option<Option<String>> {
        let mut names = Vec::new();
        for p in people {
            if let Some(name) = truthy_text(get(get(p, "person"), "name"))? {
                names.push(name);
            }
        }
        Some((!names.is_empty()).then(|| names.join(", ")))
    };
    let cast = names(list(get(embedded, "cast"))?.iter().take(8).collect())?;
    let crew = list(get(embedded, "crew"))?.iter();
    let creators = names(crew.filter(|c| c["type"] == "Creator").collect())?;
    let image = get(show, "image");
    let poster = match truthy_text(get(image, "original"))? {
        Some(original) => Some(original),
        None => truthy_text(get(image, "medium"))?,
    };
    let rating = get(get(show, "rating"), "average").as_f64();
    Some(Show {
        id,
        summary: truthy_text(get(show, "summary"))?.and_then(|html| plain(&html)),
        cast,
        creators,
        poster,
        rating: rating.filter(|r| *r > 0.0),
    })
}

/// A series TMDB does not know that lacks its description or cast.
struct Bare {
    id: String,
    name: String,
    trimmed: Option<String>,
    year: f64,
}

fn bare_series(c: &rusqlite::Connection) -> rusqlite::Result<Vec<Bare>> {
    let mut bare: Vec<Bare> = c
        .prepare(
            "SELECT id, name, trimmedName, year FROM content_meta
             WHERE type = 'series' AND tmdbId IS NULL AND isRepresentative = 1
               AND (COALESCE(overview, '') = '' OR COALESCE(\"cast\", '') = '')",
        )?
        .query_map([], |r| {
            let year: Option<String> = r.get(3)?;
            Ok(Bare {
                id: r.get(0)?,
                name: r.get::<_, Option<String>>(1)?.unwrap_or_default(),
                trimmed: r.get(2)?,
                year: year.as_deref().and_then(js_number).unwrap_or(0.0),
            })
        })?
        .collect::<Result<_, _>>()?;
    // Newest first; a year that is no number is none.
    bare.sort_by(|a, b| {
        let year = |s: &Bare| known(s.year).unwrap_or(0.0);
        year(b).total_cmp(&year(a))
    });
    Ok(bare)
}

/// Only what is still empty is filled. Whether anything was.
fn fill_series(
    c: &rusqlite::Connection,
    id: &str,
    show: &Show,
    now: u64,
) -> rusqlite::Result<bool> {
    let written = c
        .prepare_cached(
            "UPDATE content_meta SET rating = COALESCE(rating, ?2), overview = COALESCE(NULLIF(overview, ''), ?3, overview),
                 \"cast\" = COALESCE(NULLIF(\"cast\", ''), ?4, \"cast\"), director = COALESCE(NULLIF(director, ''), ?5, director),
                 poster = COALESCE(NULLIF(poster, ''), ?6, poster), updatedAt = ?7
             WHERE id = ?1 AND tmdbId IS NULL AND ((rating IS NULL AND ?2 IS NOT NULL) OR (COALESCE(overview, '') = '' AND ?3 IS NOT NULL)
                 OR (COALESCE(\"cast\", '') = '' AND ?4 IS NOT NULL) OR (COALESCE(director, '') = '' AND ?5 IS NOT NULL)
                 OR (COALESCE(poster, '') = '' AND ?6 IS NOT NULL))",
        )?
        .execute(params![
            id,
            show.rating,
            show.summary,
            show.cast,
            show.creators,
            show.poster,
            sequelize_date(now)
        ])?;
    Ok(written > 0)
}

/// metaEnrichment.ts enrichFromTvmaze: each such series is asked for once (`tvmaze_series_<id>` keeps the
/// answer), newest first.
pub(crate) async fn tvmaze<W: Web>(x: &Run<'_, W>) -> Result<Filled, Trouble> {
    let mut done = Filled::default();
    if !x.is_tvmaze_on {
        return Ok(done);
    }
    let mut source = Tvmaze {
        web: x.web,
        last: None,
    };
    let mut misses = 0;
    for series in x.with_db(|c| bare_series(c))? {
        let key = format!("tvmaze_series_{}", series.id);
        if x.with_db(|c| list_store::read(c, &key))?.is_some() {
            continue;
        }
        if !exact(&series.name) {
            done.odd += 1;
            continue;
        }
        let stripped = x.rules.strip_release_noise(&series.name);
        let trimmed = series.trimmed.as_deref().unwrap_or("");
        let title = [stripped.as_str(), trimmed, series.name.as_str()]
            .into_iter()
            .find(|t| !t.is_empty())
            .unwrap_or("");
        let channel = x.rules.channel_of(&series.name);
        done.looked += 1;
        let (kept, show) = match source.find(title, series.year, channel.as_deref()).await {
            None => {
                done.odd += 1;
                continue;
            }
            Some(Search::NoAnswer) => {
                misses += 1;
                if misses >= NO_ANSWER_LIMIT {
                    done.stopped = true;
                    break;
                }
                continue;
            }
            Some(Search::None) => (NOT_FOUND.to_string(), None),
            Some(Search::Found(show)) => (format!("{{\"id\":{}}}", show.id), Some(show)),
        };
        misses = 0;
        done.answered += 1;
        let now = x.web.now_ms();
        done.filled += usize::from(x.with_db(|c| {
            // Together: a series whose answer is kept is not asked for again.
            let t = c.transaction_with_behavior(TransactionBehavior::Immediate)?;
            list_store::write(&t, &key, &kept, now)?;
            let is_filled = match &show {
                Some(show) => fill_series(&t, &series.id, show, now)?,
                None => false,
            };
            t.commit()?;
            Ok(is_filled)
        })?);
    }
    Ok(done)
}

// ── IMDb's ratings ─────────────────────────────────────────────────────────────

const RATINGS_KEY: &str = "imdb_ratings_synced_at";
const RATINGS_EVERY_MS: u64 = 20 * 60 * 60 * 1000;
/// Titles in one transaction, so that a viewer's save never waits long, and the pause after it.
const AT_ONCE: usize = 1000;
const BETWEEN_MS: u64 = 20;
/// A line is about 20 bytes.
const LINE_MAX: usize = 64 * 1024;

/// Reads the unpacked file as it comes: id, rating and votes of the titles in `wanted`.
struct Ratings<'a> {
    wanted: &'a HashSet<String>,
    line: Vec<u8>,
    lines: usize,
    found: Vec<(String, f64, f64)>,
}

impl Ratings<'_> {
    fn end_line(&mut self) {
        let line = std::mem::take(&mut self.line);
        let line = String::from_utf8_lossy(&line);
        let mut fields = line.trim_end_matches('\r').split('\t');
        self.lines += usize::from(!line.is_empty());
        let Some(id) = fields.next().filter(|id| self.wanted.contains(*id)) else {
            return;
        };
        let mut number = || fields.next().and_then(js_number).filter(|n| *n > 0.0);
        if let (Some(rating), Some(votes)) = (number(), number()) {
            self.found.push((id.to_string(), rating, votes));
        }
    }
}

impl Write for Ratings<'_> {
    fn write(&mut self, bytes: &[u8]) -> std::io::Result<usize> {
        let mut parts = bytes.split(|b| *b == b'\n');
        self.line.extend_from_slice(parts.next().unwrap_or(&[]));
        for part in parts {
            self.end_line();
            self.line.extend_from_slice(part);
        }
        if self.line.len() > LINE_MAX {
            return Err(std::io::Error::other("a line without an end"));
        }
        Ok(bytes.len())
    }

    fn flush(&mut self) -> std::io::Result<()> {
        Ok(())
    }
}

async fn read_ratings<W: Web>(
    web: &W,
    wanted: &HashSet<String>,
) -> Result<Vec<(String, f64, f64)>, String> {
    let mut unpack = MultiGzDecoder::new(Ratings {
        wanted,
        line: Vec::new(),
        lines: 0,
        found: Vec::new(),
    });
    let mut take =
        |part: &[u8]| -> Result<(), String> { unpack.write_all(part).map_err(|e| e.to_string()) };
    web.ratings_file(&mut take).await?;
    // An error too when the file was cut off.
    let mut ratings = unpack.finish().map_err(|e| e.to_string())?;
    ratings.end_line();
    if ratings.lines == 0 {
        return Err("an empty file".into());
    }
    Ok(ratings.found)
}

/// imdbRatings.ts syncImdbRatings, at most every 20 hours: written when the rating changed or the votes
/// moved by a twentieth. How many were written.
pub(crate) async fn imdb_ratings<W: Web>(x: &Run<'_, W>) -> Result<Filled, Trouble> {
    let mut done = Filled::default();
    let last = x.with_db(|c| {
        c.query_row(
            "SELECT CAST(value AS TEXT) FROM system_config WHERE key = ?1",
            [RATINGS_KEY],
            |r| r.get::<_, Option<String>>(0),
        )
        .optional()
    })?;
    let last = last.flatten().and_then(|at| at.parse::<f64>().ok());
    if is_within(x.web.now_ms(), last.unwrap_or(0.0) as u64, RATINGS_EVERY_MS) {
        return Ok(done);
    }
    let wanted: HashSet<String> = x.with_db(|c| {
        c.prepare("SELECT DISTINCT imdbId FROM content_meta WHERE imdbId IS NOT NULL")?
            .query_map([], |r| r.get(0))?
            .collect()
    })?;
    if wanted.is_empty() {
        return Ok(done);
    }
    done.looked = wanted.len();
    let found = match read_ratings(x.web, &wanted).await {
        Ok(found) => found,
        Err(why) => {
            crate::log(serde_json::json!({ "event": "imdb_ratings_failed", "error": why }));
            done.stopped = true;
            return Ok(done);
        }
    };
    done.answered = found.len();
    for (i, some) in found.chunks(AT_ONCE).enumerate() {
        if i > 0 {
            x.web.wait(BETWEEN_MS).await;
        }
        done.filled += x.with_db(|c| {
            let t = c.transaction_with_behavior(TransactionBehavior::Immediate)?;
            let mut written = 0;
            {
                let mut update = t.prepare_cached(
                    "UPDATE content_meta SET imdbRating = ?2, imdbVotes = ?3
                     WHERE imdbId = ?1 AND (imdbRating IS NOT ?2 OR imdbVotes IS NULL
                       OR abs(imdbVotes - ?3) * 20 >= max(imdbVotes, 1))",
                )?;
                for (id, rating, votes) in some {
                    written += update.execute(params![id, rating, votes])?;
                }
            }
            t.commit()?;
            Ok(written)
        })?;
    }
    let now = x.web.now_ms();
    x.with_db(|c| set_config(c, RATINGS_KEY, &now.to_string(), now))?;
    Ok(done)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::tmdb_http::stand_in;
    use flate2::Compression;
    use flate2::write::GzEncoder;
    use portalcast_net::testing::sites::Stub;
    use serde_json::json;

    // What the passes ask and store is replayed against Node's in enrich_run.rs.

    fn packed(text: &str) -> Vec<u8> {
        let mut gz = GzEncoder::new(Vec::new(), Compression::default());
        gz.write_all(text.as_bytes()).unwrap();
        gz.finish().unwrap()
    }

    fn ratings_of(bytes: &[u8], at_once: usize) -> Result<Vec<(String, f64, f64)>, String> {
        let wanted: HashSet<String> = ["tt1", "tt2", "tt3"].map(String::from).into();
        let mut unpack = MultiGzDecoder::new(Ratings {
            wanted: &wanted,
            line: Vec::new(),
            lines: 0,
            found: Vec::new(),
        });
        for part in bytes.chunks(at_once) {
            unpack.write_all(part).map_err(|e| e.to_string())?;
        }
        let mut ratings = unpack.finish().map_err(|e| e.to_string())?;
        ratings.end_line();
        Ok(ratings.found)
    }

    #[test]
    fn the_ratings_file_is_read_in_parts_of_any_size() {
        let text =
            "tconst\taverageRating\tnumVotes\ntt1\t7.5\t10\r\ntt9\t1\t1\ntt2\t0\t5\ntt3\t8\t9";
        let want = vec![
            ("tt1".to_string(), 7.5, 10.0),
            ("tt3".to_string(), 8.0, 9.0),
        ];
        let bytes = packed(text);
        for at_once in [1, 7, 4096] {
            assert_eq!(ratings_of(&bytes, at_once), Ok(want.clone()), "{at_once}");
        }
        // Cut off anywhere it is no file.
        for cut in 1..bytes.len() {
            assert!(ratings_of(&bytes[..cut], 4096).is_err(), "{cut}");
        }
        assert!(ratings_of(b"<html>", 4096).is_err());
    }

    #[test]
    fn a_clock_set_back_costs_one_gap() {
        assert_eq!(still_to_wait(1_000_000, 1_000_100), TVMAZE_GAP_MS - 100);
        assert_eq!(still_to_wait(1_000_000, 1_000_000 + TVMAZE_GAP_MS), 0);
        assert_eq!(still_to_wait(1_000_000, 1_000), TVMAZE_GAP_MS);
    }

    #[test]
    fn the_right_show_is_picked() {
        let show = |name: &str, premiered: Value| json!({ "network": { "name": name }, "premiered": premiered });
        let (a, b) = (
            show("Star TV India", json!("1999-01-01")),
            show("Other", json!("2010-05-05")),
        );
        let picked =
            |year: f64, channel: Option<&str>| pick(&[&a, &b], year, channel).unwrap().cloned();
        assert_eq!(picked(0.0, Some("Star HD")), Some(a.clone()));
        assert_eq!(picked(2011.0, None), Some(b.clone()));
        assert_eq!(picked(2015.0, None), None);
        assert_eq!(picked(f64::NAN, None), None);
        // Alone it is taken, unless it began after our year.
        assert!(pick(&[&b], 2015.0, None).unwrap().is_some());
        assert!(pick(&[&b], 2008.0, None).unwrap().is_none());
        assert_eq!(pick(&[], 2008.0, None), Some(None));
        assert_eq!(
            plain("<p>A <b>b</b>&amp;c</p>\n").as_deref(),
            Some("A b &c")
        );
        assert_eq!(plain("<p> </p>"), None);
        assert!(is_percent("91%") && !is_percent("%") && !is_percent("1000%"));
    }

    /// TMDB, OMDb, TVmaze and IMDb over a real connection to a stub.
    #[tokio::test]
    async fn a_refusal_is_told_from_no_answer_and_from_none() {
        let (stub, port) = Stub::start().await;
        let sites = [
            "api.themoviedb.org",
            "www.omdbapi.com",
            "api.tvmaze.com",
            "datasets.imdbws.com",
        ];
        let keys = ["a key&1".to_string()];
        let web = Online::new(stand_in(port, &sites), Key::new("made-up"), &keys);
        for (page, said) in [
            (
                json!({ "text": "{\"id\":1}" }),
                Said::Json(json!({ "id": 1 })),
            ),
            (json!({ "text": "null" }), Said::Json(Value::Null)),
            (json!({ "status": 404, "text": "{}" }), Said::Missing),
            (json!({ "status": 401, "text": "{}" }), Said::NoAnswer),
            (json!({ "status": 429, "text": "{}" }), Said::NoAnswer),
            (json!({ "status": 503, "text": "{}" }), Said::NoAnswer),
            (json!({ "text": "<html>" }), Said::NoAnswer),
            (json!({ "text": "" }), Said::NoAnswer),
            (json!({ "frame": "none" }), Said::NoAnswer),
        ] {
            stub.show(json!({ "api.themoviedb.org/3/movie/1": page }));
            assert_eq!(web.tmdb("/movie/1?x=y").await, said, "{page}");
        }
        assert_eq!(stub.times("api.themoviedb.org/3/movie/1?x=y"), 1);
        let nobody = Online::new(stand_in(port, &sites), None, &[]);
        assert_eq!(nobody.tmdb("/movie/1?x=y").await, Said::NoAnswer);
        assert_eq!(nobody.omdb(0, "tt1").await, Got::NoAnswer);

        stub.show(json!({ "www.omdbapi.com/": { "status": 401, "text": "{}" } }));
        assert_eq!(web.omdb(0, "tt1").await, Got::Refused(401));
        assert_eq!(stub.times("/?i=tt1&apikey=a%20key%261"), 1);
        // One status for both: the text tells which.
        for (error, event, why) in [
            (
                "Request limit reached!",
                "omdb_key_refused",
                "daily limit used up",
            ),
            (
                "Invalid API key!",
                "omdb_key_invalid",
                "OMDb does not accept it: correct or remove it in the settings",
            ),
        ] {
            let answer = json!({ "Response": "False", "Error": error });
            let page = json!({ "status": 401, "text": answer.to_string() });
            stub.show(json!({ "www.omdbapi.com/": page }));
            assert_eq!(web.omdb(0, "tt1").await, Got::Json(answer.clone()));
            // A used-up limit is no refused key.
            let is_refused = event == "omdb_key_invalid";
            assert_eq!(refused_keys::is_refused(OMDB, &keys[0]), is_refused);
            let line = key_line(1, key_trouble(&answer), 200);
            assert_eq!(line, json!({ "event": event, "key": 2, "error": why }));
        }
        let other = json!({ "Response": "False", "Error": "Incorrect IMDb ID." });
        assert_eq!(key_trouble(&other), None);
        stub.show(json!({ "api.tvmaze.com/shows/1": { "text": "[1]" } }));
        assert_eq!(web.tvmaze("/shows/1").await, Got::Json(json!([1])));
        assert_eq!(web.tvmaze("/shows/2").await, Got::Refused(404));
        stub.show(json!({ "api.tvmaze.com/shows/1": { "text": "<html>" } }));
        assert_eq!(web.tvmaze("/shows/1").await, Got::Unreadable);

        stub.show(json!({ "datasets.imdbws.com/title.ratings.tsv.gz": { "text": "bytes" } }));
        let mut all = Vec::new();
        let mut take = |part: &[u8]| -> Result<(), String> {
            all.extend_from_slice(part);
            Ok(())
        };
        assert_eq!(web.ratings_file(&mut take).await, Ok(()));
        assert_eq!(all, b"bytes");
        stub.show(json!({}));
        assert!(web.ratings_file(&mut |_| Ok(())).await.is_err());
    }
}
