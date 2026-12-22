//! The logos of the TV channels named in titles ("Zee5 : ..."), and which of those channels Live TV has
//! (src/content/channels.ts). cards.rs and discover_route.rs show them. rust/tests/cases/admin-titles.json is
//! recorded from Node.
//!
//! `read` takes them from the channel list and from what is kept of TMDB's. `find_new` asks TMDB for the networks of
//! a few matched shows of each channel, and keeps the answers; a channel without a logo is asked for again after a
//! week.
//!
//! Not as Node, on purpose: a channel TMDB gave no answer for stays open for the next run, and a run ends when TMDB
//! is away. Node notes "none" for every channel then, for a week.
#![allow(dead_code)] // wired by the lead

use crate::admin_titles::IMAGES;
use crate::api::object;
use crate::enrich_run::{Asks, Run, Trouble};
use crate::enrich_sources::Web;
use crate::js_json::{JsObject, restringify};
use crate::list_store;
use crate::title_clean::CHANNELS;
use crate::tmdb_http::Said;
use regex::Regex;
use rusqlite::Connection;
use serde_json::{Value, json};
use std::collections::{HashMap, HashSet};
use std::sync::LazyLock;

/// Where TMDB's logos are kept: `{channel: {"logo": address | null, "at": ms}}`.
const KEPT: &str = "channel_logos_tmdb";
const AGAIN_MS: f64 = 7.0 * 24.0 * 60.0 * 60.0 * 1000.0;
/// Between two questions about one channel.
const PAUSE_MS: u64 = 250;
const SHOWS_MAX: usize = 3;

/// As the answer stamp has them (channels.ts channelStampState).
#[derive(Clone, Debug, Default, PartialEq)]
pub struct Logos {
    /// "=" and TMDB's address, or the provider's path; a channel without a logo is not in it.
    pub logos: HashMap<String, String>,
    /// The channels Live TV has, in CHANNELS' order.
    pub live: Vec<String>,
}

/// channels.ts norm: "ZEE TELUGU HD" and "Zee Telugu 4K (hevc)" are "zee telugu".
fn plain(name: &str) -> String {
    static NOISE: LazyLock<Regex> = LazyLock::new(|| {
        let pattern = r"(?-u:\b)(?:4k|uhd|fhd|hd|sd|hevc|h265|india|usa|us|uk|canada|europe|eu|asia|middle east|me|africa|aus|australia|cc|backup|\+[0-9]+)(?-u:\b)|[()*]";
        Regex::new(pattern).expect("a channel's noise")
    });
    let name = name.to_lowercase();
    let name = NOISE.replace_all(&name, " ").replace('&', " and ");
    let words = name.split(|c: char| !(c.is_ascii_lowercase() || c.is_ascii_digit()));
    let words: Vec<&str> = words.filter(|word| !word.is_empty()).collect();
    words.join(" ")
}

/// How good a channel's entry is as the source of its logo: in HD, and not of a list for people abroad.
fn score(name: &str) -> u8 {
    static HD: LazyLock<Regex> = LazyLock::new(|| Regex::new(r"(?-u:\b)HD(?-u:\b)").expect("HD"));
    static INDIA: LazyLock<Regex> =
        LazyLock::new(|| Regex::new(r"(?-u:\b)INDIA(?-u:\b)").expect("India"));
    static ABROAD: LazyLock<Regex> = LazyLock::new(|| {
        Regex::new(r"(?-u:\b)(?:USA|UK|CANADA|EUROPE)(?-u:\b)").expect("lists for abroad")
    });
    let name = name.to_uppercase();
    let is_home = INDIA.is_match(&name) || !ABROAD.is_match(&name);
    2 * u8::from(HD.is_match(&name)) + u8::from(is_home)
}

/// portalAssets.ts channelLogoPath. `context`: the portal's path, which its own logos begin with.
fn logo_path(logo: &str, context: &str) -> String {
    if logo.starts_with("http") {
        return logo.to_string();
    }
    let context = if context.is_empty() {
        String::new()
    } else {
        format!("/{context}")
    };
    if logo.contains('/') {
        format!("{context}/{}", logo.strip_prefix('/').unwrap_or(logo))
    } else {
        format!("{context}/misc/logos/320/{logo}")
    }
}

/// What is kept of TMDB's; nothing when it cannot be read.
fn kept(c: &Connection) -> rusqlite::Result<JsObject> {
    let held = list_store::read(c, KEPT)?.and_then(|held| restringify(&held.json));
    let kept = held.and_then(|json| JsObject::from_js(&json));
    Ok(kept.unwrap_or_else(|| JsObject::from_js("{}").expect("an empty object")))
}

fn entry(kept: &JsObject, channel: &str) -> Option<Value> {
    serde_json::from_str(kept.get(channel)?).ok()
}

fn logo_in(entry: &Value) -> Option<&str> {
    entry["logo"].as_str().filter(|logo| !logo.is_empty())
}

/// channels.ts loadLogos: at the start, every ten minutes, and when the channel list or TMDB's logos changed.
pub fn read(c: &Connection, context: &str) -> rusqlite::Result<Logos> {
    let kept = kept(c)?;
    let mut names: HashSet<String> = HashSet::new();
    let mut best: HashMap<String, (u8, String)> = HashMap::new();
    let mut channels =
        c.prepare_cached("SELECT name, logo FROM channels WHERE name IS NOT NULL")?;
    let mut rows = channels.query([])?;
    while let Some(row) = rows.next()? {
        let (name, logo): (String, Option<String>) = (row.get(0)?, row.get(1)?);
        let key = plain(&name);
        if let Some(logo) = logo.filter(|logo| !logo.is_empty() && !key.is_empty()) {
            let score = score(&name);
            if best.get(&key).is_none_or(|(before, _)| score > *before) {
                best.insert(key.clone(), (score, logo));
            }
        }
        names.insert(key);
    }
    let mut found = Logos::default();
    for (channel, spellings) in CHANNELS {
        let spellings = std::iter::once(channel).chain(*spellings);
        let spellings: Vec<String> = spellings.map(|name| plain(name)).collect();
        if spellings.iter().any(|name| names.contains(name)) {
            found.live.push(channel.to_string());
        }
        let at_tmdb = entry(&kept, channel);
        let logo = match at_tmdb.as_ref().and_then(logo_in) {
            Some(logo) => Some(format!("={logo}")),
            None => {
                let theirs = spellings.iter().find_map(|name| best.get(name));
                theirs.map(|(_, logo)| logo_path(logo, context))
            }
        };
        if let Some(logo) = logo {
            found.logos.insert(channel.to_string(), logo);
        }
    }
    Ok(found)
}

/// channels.ts sameChannel: a network of TMDB's is this channel.
fn is_same(network: &str, channel: &str, spellings: &[&str]) -> bool {
    let network = plain(network);
    if network.is_empty() {
        return false;
    }
    let begins = |a: &str, b: &str| a.strip_prefix(b).is_some_and(|rest| rest.starts_with(' '));
    let mut all = std::iter::once(&channel).chain(spellings);
    all.any(|name| {
        let name = plain(name);
        name == network || (name.len() >= 4 && (begins(&network, &name) || begins(&name, &network)))
    })
}

/// The logo of a channel among a show's networks. The outer None: this is no answer to that.
fn logo_among(show: &Value, channel: &str, spellings: &[&str]) -> Option<Option<String>> {
    let networks = show["networks"].as_array()?;
    let logo = networks.iter().find_map(|network| {
        let path = network["logo_path"]
            .as_str()
            .filter(|p| p.starts_with('/'))?;
        let name = network["name"].as_str().unwrap_or("");
        is_same(name, channel, spellings).then_some(path)
    });
    Some(logo.map(|path| {
        // At a size TMDB draws its .svg files as .png.
        let cut = path.len().saturating_sub(4);
        let path = match path.get(cut..) {
            Some(end) if end.eq_ignore_ascii_case(".svg") => format!("{}.png", &path[..cut]),
            _ => path.to_string(),
        };
        format!("{IMAGES}/w185{path}")
    }))
}

/// What `find_new` did.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct Found {
    pub looked: usize,
    pub found: usize,
    /// Channels TMDB gave no answer for.
    pub open: usize,
}

/// The matched shows of each of `due`, the first few of each.
fn shows_of<W>(x: &Run<'_, W>, due: &HashSet<&str>) -> Result<HashMap<String, Vec<i64>>, Trouble> {
    x.with_db(|c| {
        let mut shows: HashMap<String, Vec<i64>> = HashMap::new();
        let mut read = c.prepare(
            "SELECT name, tmdbId FROM content_meta WHERE type = 'series' AND tmdbId IS NOT NULL AND name IS NOT NULL \
             AND (instr(name, ':') > 0 OR instr(name, '|') > 0 OR instr(name, ' - ') > 0)",
        )?;
        let mut rows = read.query([])?;
        while let Some(row) = rows.next()? {
            let (name, id): (String, i64) = (row.get(0)?, row.get(1)?);
            let channel = x.rules.channel_of(&name);
            let Some(channel) = channel.filter(|channel| due.contains(channel.as_str())) else {
                continue;
            };
            let list = shows.entry(channel).or_default();
            if list.len() < SHOWS_MAX && !list.contains(&id) {
                list.push(id);
            }
        }
        Ok(shows)
    })
}

/// channels.ts resolveTmdbChannelLogos: a minute after the start. On a thread of its own, as enrich_run.rs; one
/// at a time. When it found any, `read` gives others than before.
pub async fn find_new<W: Web>(x: &Run<'_, W>) -> Result<Found, Trouble> {
    let mut kept = x.with_db(|c| kept(c))?;
    let now = x.web.now_ms() as f64;
    let is_due = |channel: &str| {
        entry(&kept, channel).is_none_or(|entry| {
            let is_old = entry["at"].as_f64().is_some_and(|at| now - at > AGAIN_MS);
            logo_in(&entry).is_none() && is_old
        })
    };
    let due = CHANNELS.iter().filter(|(channel, _)| is_due(channel));
    let due: Vec<_> = due.collect();
    let mut done = Found::default();
    if due.is_empty() {
        return Ok(done);
    }
    let names: HashSet<&str> = due.iter().map(|(channel, _)| *channel).collect();
    let shows = shows_of(x, &names)?;
    let mut asks = Asks::new("channel logos");
    for (channel, spellings) in due {
        if asks.is_stopped() {
            break;
        }
        let mut logo = None;
        let mut is_open = false;
        for id in shows.get(*channel).into_iter().flatten() {
            let answer = match x.web.tmdb(&format!("/tv/{id}?language=en-US")).await {
                Said::Json(show) => logo_among(&show, channel, spellings),
                Said::Missing => Some(None),
                Said::NoAnswer => None,
            };
            match answer {
                Some(found) => {
                    asks.answered();
                    logo = found;
                }
                None => {
                    is_open = true;
                    asks.missed(x.web).await;
                }
            }
            if logo.is_some() || asks.is_stopped() {
                break;
            }
            x.web.wait(PAUSE_MS).await;
        }
        if logo.is_none() && is_open {
            done.open += 1;
            continue;
        }
        done.looked += 1;
        done.found += usize::from(logo.is_some());
        let entry = [
            ("logo", Some(logo.into())),
            ("at", Some(x.web.now_ms().into())),
        ];
        kept.set(channel, Some(object(&entry)));
    }
    if done.looked > 0 {
        let (json, now) = (kept.to_json(), x.web.now_ms());
        x.with_db(|c| list_store::write(c, KEPT, &json, now))?;
    }
    crate::front::log(json!({
        "event": "channel_logos", "looked": done.looked, "found": done.found, "open": done.open
    }));
    Ok(done)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::enrich_fixups::tests::{Stand, away, database, run, title};
    use crate::title_clean::Rules;

    #[tokio::test]
    async fn logos_are_found_and_shown_as_node_does() {
        let data: Value =
            serde_json::from_str(include_str!("../tests/cases/admin-titles.json")).unwrap();
        let data = &data["channels"];
        let (now, rules) = (data["now"].as_u64().unwrap(), Rules::new(None));
        let db = database(&data["tables"]);
        let kept = data["kept"].to_string();
        list_store::write(&db.lock().unwrap(), KEPT, &kept, now).unwrap();
        let asks = data["asks"].as_array().unwrap();
        let web = Stand::new(now, asks, None);
        let done = find_new(&run(&web, &db, &rules)).await.unwrap();
        assert_eq!((done.found, done.open), (3, 0));
        let asked: Vec<&str> = asks.iter().map(|a| a["ask"].as_str().unwrap()).collect();
        assert_eq!(web.asked(), asked);
        let c = db.lock().unwrap();
        let stored = list_store::read(&c, KEPT).unwrap().unwrap().json;
        let stored: Value = serde_json::from_str(&stored).unwrap();
        // With the time of each: the pauses are Node's too.
        assert_eq!(stored, data["stored"]);
        let shown = read(&c, data["context"].as_str().unwrap()).unwrap();
        assert_eq!(json!(shown.logos), data["stamp"]["channelLogos"]);
        assert_eq!(json!(shown.live), data["stamp"]["liveChannels"]);
    }

    #[tokio::test]
    async fn a_channel_without_an_answer_stays_open() {
        let rules = Rules::new(None);
        let show = title("series_1", json!({ "name": "Zee5 : One", "tmdbId": 5 }));
        let db = database(&json!({ "content_meta": [show] }));
        let web = Stand::new(1_798_000_000_000, &[], Some(away()));
        let done = find_new(&run(&web, &db, &rules)).await.unwrap();
        assert_eq!((done.found, done.open), (0, 1));
        assert_eq!(done.looked, CHANNELS.len() - 1);
        let answer = json!({ "json": { "networks": [{ "name": "ZEE5", "logo_path": "/z.png" }] } });
        let web = Stand::new(1_798_000_000_000, &[], Some(answer));
        let done = find_new(&run(&web, &db, &rules)).await.unwrap();
        assert_eq!((done.looked, done.found, done.open), (1, 1, 0));
        let again = find_new(&run(&web, &db, &rules)).await.unwrap();
        assert_eq!((again, web.asked().len()), (Found::default(), 1));
    }

    #[test]
    fn a_logo_without_an_address_is_the_portals() {
        assert_eq!(logo_path("a.png", ""), "/misc/logos/320/a.png");
        assert_eq!(logo_path("a.png", "c"), "/c/misc/logos/320/a.png");
        assert_eq!(logo_path("/x/a.png", "c"), "/c/x/a.png");
        assert_eq!(logo_path("x/a.png", ""), "/x/a.png");
        assert_eq!(logo_path("https://a.invalid/b", "c"), "https://a.invalid/b");
    }
}
