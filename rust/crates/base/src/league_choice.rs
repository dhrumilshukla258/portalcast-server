//! The leagues of Sports that a viewer can choose from, and how a choice is cleaned (Node: src/content/sports.ts).
//! Sports itself (`sports_leagues.rs`, which passes these on) and the write of a viewer's preferences
//! (`viewer_writes.rs`) both go by them. rust/tests/cases/sports.json, recorded from Node, is replayed in
//! `sports_leagues.rs`.

use crate::settings::js_trim;
use serde_json::Value;
use std::collections::HashSet;

/// Most leagues a viewer (or the admin) can have.
pub const MAX_LEAGUES: usize = 20;

/// Every league sporting-events.org offers, grouped by sport (sports.ts CATALOGUE).
pub const CATALOGUE: &[&str] = &[
    "premier-league",
    "la-liga",
    "serie-a",
    "bundesliga",
    "ligue-1",
    "champions-league",
    "europa-league",
    "conference-league",
    "fa-cup",
    "nations-league",
    "fifa-world-cup",
    "copa-america",
    "football",
    "cricket",
    "ipl",
    "the-ashes",
    "champions-trophy",
    "tennis",
    "wimbledon",
    "french-open",
    "australian-open",
    "us-open-tennis",
    "atp-finals",
    "davis-cup",
    "table-tennis",
    "formula-1",
    "motogp",
    "nascar",
    "indycar",
    "wrc",
    "le-mans",
    "motorsport",
    "nba",
    "basketball",
    "march-madness",
    "nfl",
    "american-football",
    "college-football",
    "super-bowl",
    "nhl-ice-hockey",
    "ice-hockey",
    "stanley-cup",
    "mlb",
    "baseball",
    "world-series",
    "rugby-union",
    "rugby-league",
    "six-nations",
    "premiership-rugby",
    "nrl",
    "golf",
    "the-masters",
    "us-open-golf",
    "pga-championship",
    "the-open-championship",
    "ryder-cup",
    "mma",
    "boxing",
    "darts",
    "premier-league-darts",
    "pdc-world-championship",
    "snooker",
    "world-snooker-championship",
    "athletics",
    "diamond-league",
    "world-athletics-championships",
    "cycling",
    "tour-de-france",
    "vuelta-a-espana",
    "giro-ditalia",
    "horse-racing",
    "royal-ascot",
    "cheltenham-festival",
    "grand-national",
    "kentucky-derby",
    "melbourne-cup",
    "swimming",
    "rowing",
    "surfing",
    "winter-sports",
    "esports",
    "kabaddi",
    "field-hockey",
    "volleyball",
    "badminton",
    "wrestling",
];

/// `String(x)` for what a viewer's list may hold, as far as it can equal a slug: text as it is,
/// a list as its items joined by commas (null is empty), anything else something no slug is.
fn js_string(v: &Value) -> String {
    match v {
        Value::String(s) => s.clone(),
        Value::Array(items) => items
            .iter()
            .map(|i| {
                if i.is_null() {
                    String::new()
                } else {
                    js_string(i)
                }
            })
            .collect::<Vec<_>>()
            .join(","),
        Value::Null => "null".into(),
        Value::Bool(b) => b.to_string(),
        Value::Number(_) => "0".into(),
        Value::Object(_) => "[object Object]".into(),
    }
}

/// sports.ts cleanLeagueChoice: known slugs only, once each, at most 20; None when not a list.
pub fn clean_league_choice(v: &Value) -> Option<Vec<String>> {
    let items = v.as_array()?;
    let known: HashSet<&str> = CATALOGUE.iter().copied().collect();
    let mut seen = HashSet::new();
    let mut out = Vec::new();
    for item in items {
        let text = js_trim(&js_string(item)).to_lowercase();
        if known.contains(text.as_str()) && seen.insert(text.clone()) {
            out.push(text);
        }
    }
    out.truncate(MAX_LEAGUES);
    Some(out)
}
