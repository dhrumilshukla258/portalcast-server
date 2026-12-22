//! The league list of Sports, as Node's content/sports.ts has it: the catalogue a viewer can
//! choose from, the names and sports of its slugs, how a viewer's choice is cleaned, and the body
//! of GET /api/v2/sports/leagues (routes/sports.ts). rust/tests/cases/sports.json is recorded
//! from Node's own functions.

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

/// sports.ts NAME_FIXES.
const NAME_FIXES: &[(&str, &str)] = &[
    ("ipl", "IPL"),
    ("nba", "NBA"),
    ("nfl", "NFL"),
    ("mlb", "MLB"),
    ("nrl", "NRL"),
    ("mma", "MMA"),
    ("wrc", "WRC"),
    ("motogp", "MotoGP"),
    ("nascar", "NASCAR"),
    ("indycar", "IndyCar"),
    ("nhl-ice-hockey", "NHL"),
    ("fa-cup", "FA Cup"),
    ("formula-1", "Formula 1"),
    ("ligue-1", "Ligue 1"),
    ("us-open-tennis", "US Open (tennis)"),
    ("us-open-golf", "US Open (golf)"),
    ("atp-finals", "ATP Finals"),
    ("pga-championship", "PGA Championship"),
    ("le-mans", "Le Mans"),
    ("giro-ditalia", "Giro d'Italia"),
    ("vuelta-a-espana", "Vuelta a España"),
    ("pdc-world-championship", "PDC World Championship"),
    ("fifa-world-cup", "FIFA World Cup"),
    ("copa-america", "Copa América"),
    ("the-ashes", "The Ashes"),
    ("the-masters", "The Masters"),
    ("the-open-championship", "The Open"),
    ("football", "Football (all)"),
    ("basketball", "Basketball (all)"),
    ("tennis", "Tennis (all)"),
    ("golf", "Golf (all)"),
    ("cricket", "Cricket (all)"),
    ("motorsport", "Motorsport (all)"),
    ("american-football", "American football (all)"),
    ("ice-hockey", "Ice hockey (all)"),
    ("baseball", "Baseball (all)"),
    ("athletics", "Athletics (all)"),
    ("cycling", "Cycling (all)"),
    ("horse-racing", "Horse racing (all)"),
    ("kabaddi", "Kabaddi (from the TV guide)"),
    ("field-hockey", "Field hockey (from the TV guide)"),
    ("volleyball", "Volleyball (from the TV guide)"),
    ("badminton", "Badminton (from the TV guide)"),
    ("wrestling", "Wrestling: WWE, AEW, TNA (from the TV guide)"),
];

/// sports.ts leagueName. A slug is ASCII (the SLUG pattern); other text is left to the callers.
pub fn league_name(slug: &str) -> String {
    if let Some((_, name)) = NAME_FIXES.iter().find(|(s, _)| *s == slug) {
        return (*name).to_string();
    }
    let words: Vec<String> = slug
        .split('-')
        .map(|w| {
            let mut chars = w.chars();
            match chars.next() {
                Some(first) => first.to_uppercase().collect::<String>() + chars.as_str(),
                None => String::new(),
            }
        })
        .collect();
    words.join(" ")
}

/// sports.ts SPORT_OF: league slug -> sport, first rule that holds one of its words wins.
const SPORT_OF: &[(&[&str], &str)] = &[
    (&["cricket", "ipl", "ashes", "champions-trophy"], "Cricket"),
    (
        &[
            "formula-1",
            "motogp",
            "nascar",
            "indycar",
            "wrc",
            "le-mans",
            "motorsport",
        ],
        "Motorsport",
    ),
    (
        &["golf", "masters", "pga", "open-championship", "ryder-cup"],
        "Golf",
    ),
    (&["table-tennis"], "Table tennis"),
    (
        &[
            "tennis",
            "wimbledon",
            "french-open",
            "australian-open",
            "atp",
            "davis-cup",
        ],
        "Tennis",
    ),
    (
        &[
            "horse-racing",
            "royal-ascot",
            "cheltenham",
            "grand-national",
            "kentucky-derby",
            "melbourne-cup",
        ],
        "Horse racing",
    ),
    (&["athletics", "diamond-league"], "Athletics"),
    (&["cycling", "tour-de-france", "vuelta", "giro"], "Cycling"),
    (&["swimming"], "Swimming"),
    (&["rowing"], "Rowing"),
    (&["surfing"], "Surfing"),
    (&["winter-sports"], "Winter sports"),
    (&["esports"], "Esports"),
    (&["kabaddi"], "Kabaddi"),
    (&["field-hockey"], "Field hockey"),
    (&["volleyball"], "Volleyball"),
    (&["badminton"], "Badminton"),
    (&["wrestling"], "Wrestling"),
    (&["darts", "pdc", "snooker"], "Darts and snooker"),
    (&["rugby", "six-nations", "nrl"], "Rugby"),
    (&["nba", "basketball", "march-madness"], "Basketball"),
    (
        &["nfl", "american-football", "college-football", "super-bowl"],
        "American football",
    ),
    (&["nhl", "ice-hockey", "stanley-cup"], "Ice hockey"),
    (&["mlb", "baseball", "world-series"], "Baseball"),
    (&["mma", "boxing", "fight"], "Combat sports"),
    (
        &[
            "football",
            "league",
            "liga",
            "serie-a",
            "bundesliga",
            "ligue",
            "cup",
            "copa",
        ],
        "Football",
    ),
];

/// sports.ts sportOf: the first rule with one of its words anywhere in the slug, else the
/// competition when it is not empty, else the slug.
pub fn sport_of(slug: &str, competition: &str) -> String {
    for (words, sport) in SPORT_OF {
        if words.iter().any(|w| slug.contains(w)) {
            return (*sport).to_string();
        }
    }
    if competition.is_empty() {
        slug.to_string()
    } else {
        competition.to_string()
    }
}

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

/// routes/sports.ts viewerLeagues for a signed-in user: the leagues in the `preferences` text of
/// their row (None: no row, a null column), or no choice. Outer None: the text is not JSON, which
/// Node answers with an error: left to Node. A choice that is empty is no choice.
pub fn viewer_choice(preferences: Option<&str>) -> Option<Option<Vec<String>>> {
    let Some(text) = preferences else {
        return Some(None);
    };
    let prefs: Value = serde_json::from_str(text).ok()?;
    let choice = prefs
        .as_object()
        .and_then(|m| m.get("sportsLeagues"))
        .and_then(clean_league_choice);
    Some(choice.filter(|c| !c.is_empty()))
}

/// The body of GET /api/v2/sports/leagues. `configured` is the admin's list as Node sent it.
pub fn leagues_body(chosen: Option<&[String]>, configured: &[String]) -> Option<String> {
    let mut json = String::from(r#"{"leagues":["#);
    for (i, id) in CATALOGUE.iter().enumerate() {
        if i > 0 {
            json.push(',');
        }
        let name = league_name(id);
        json.push_str(&format!(
            r#"{{"id":{},"name":{},"sport":{}}}"#,
            serde_json::to_string(id).ok()?,
            serde_json::to_string(&name).ok()?,
            serde_json::to_string(&sport_of(id, &name)).ok()?,
        ));
    }
    json.push_str(r#"],"chosen":"#);
    json.push_str(&serde_json::to_string(chosen.unwrap_or(configured)).ok()?);
    json.push_str(r#","defaults":"#);
    json.push_str(&serde_json::to_string(configured).ok()?);
    json.push_str(&format!(r#","max":{MAX_LEAGUES}}}"#));
    Some(json)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn recorded() -> Value {
        let path =
            std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("rust/tests/cases/sports.json");
        serde_json::from_str(&std::fs::read_to_string(path).unwrap()).unwrap()
    }

    #[test]
    fn names_and_sports_match_nodes() {
        let data = recorded();
        let mut checked = 0;
        for row in data["leagueNames"].as_array().unwrap() {
            let slug = row[0].as_str().unwrap();
            assert_eq!(league_name(slug), row[1].as_str().unwrap(), "{slug}");
            checked += 1;
        }
        for row in data["sportOf"].as_array().unwrap() {
            let (slug, competition) = (row[0].as_str().unwrap(), row[1].as_str().unwrap());
            assert_eq!(
                sport_of(slug, competition),
                row[2].as_str().unwrap(),
                "{slug}"
            );
            checked += 1;
        }
        assert!(checked >= 150, "{checked}");
        assert_eq!(CATALOGUE.len(), data["catalogue"].as_array().unwrap().len());
        for (a, b) in CATALOGUE.iter().zip(data["catalogue"].as_array().unwrap()) {
            assert_eq!(*a, b.as_str().unwrap());
        }
    }

    #[test]
    fn viewer_choices_are_cleaned_as_nodes_do() {
        let data = recorded();
        let mut checked = 0;
        for row in data["choices"].as_array().unwrap() {
            let got = clean_league_choice(&row[0]);
            let want: Option<Vec<String>> = row[1]
                .as_array()
                .map(|l| l.iter().map(|s| s.as_str().unwrap().to_string()).collect());
            assert_eq!(got, want, "{}", row[0]);
            checked += 1;
        }
        assert!(checked >= 20, "{checked}");
        assert_eq!(viewer_choice(None), Some(None));
        assert_eq!(viewer_choice(Some("not json")), None);
        assert_eq!(viewer_choice(Some(r#"{"theme":"x"}"#)), Some(None));
        assert_eq!(viewer_choice(Some(r#"{"sportsLeagues":[]}"#)), Some(None));
        assert_eq!(
            viewer_choice(Some(r#"{"sportsLeagues":"cricket"}"#)),
            Some(None)
        );
        assert_eq!(viewer_choice(Some(r#""text""#)), Some(None));
        assert_eq!(
            viewer_choice(Some(r#"{"sportsLeagues":["Cricket"," tennis ","x"]}"#)),
            Some(Some(vec!["cricket".into(), "tennis".into()]))
        );
    }

    #[test]
    fn the_leagues_answer_matches_nodes_route() {
        let path = std::path::Path::new(env!("CARGO_MANIFEST_DIR"))
            .join("rust/tests/cases/sports-answers.json");
        let data: Value = serde_json::from_str(&std::fs::read_to_string(path).unwrap()).unwrap();
        let mut checked = 0;
        for case in data["leaguesBodies"].as_array().unwrap() {
            let configured: Vec<String> = case["configured"]
                .as_array()
                .unwrap()
                .iter()
                .map(|s| s.as_str().unwrap().to_string())
                .collect();
            let chosen = viewer_choice(case["preferences"].as_str()).unwrap();
            let body = leagues_body(chosen.as_deref(), &configured).unwrap();
            assert_eq!(body, case["body"].as_str().unwrap(), "{}", case["user"]);
            checked += 1;
        }
        assert!(checked >= 3, "{checked}");
    }
}
