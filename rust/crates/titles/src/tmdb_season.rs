//! What a title's page asks of TMDB when it is opened (src/content/tmdb.ts fetchTvSeasonAsked, fetchTvSeasonCount):
//! a season's episodes, and how many seasons a show has. One request each, never sent twice.

use crate::enrich_sources::Web;
use crate::match_rules::{get, to_number};
use crate::tmdb_http::Said;
use crate::tmdb_meta::{IMG_BASE, season_count_of};
use serde_json::{Value, json};

/// What `xtream_cache` holds of a season TMDB has no episodes of (tmdbEpisodes.ts).
pub const NO_SEASON: &str = r#"{"_none":true}"#;

/// A season's episodes as JSON text, as they are kept. Some(None): TMDB has none. None: no answer, or none that can
/// be read, and nothing may be kept.
pub async fn episodes<W: Web>(web: &W, show: i64, season: i64) -> Option<Option<String>> {
    let path = format!("/tv/{show}/season/{season}?language=en-US");
    let data = match web.tmdb(&path).await {
        Said::Json(data) => data,
        Said::Missing => return Some(None),
        Said::NoAnswer => return None,
    };
    let Some(list) = get(&data, "episodes").as_array() else {
        return Some(None);
    };
    let list = list.iter().map(episode).collect::<Option<Vec<_>>>()?;
    Some((!list.is_empty()).then(|| Value::from(list).to_string()))
}

/// One episode as Node keeps it; a field that is no text is none.
fn episode(data: &Value) -> Option<Value> {
    data.as_object()?;
    let number = to_number(get(data, "episode_number"))
        .filter(|n| n.fract() == 0.0 && n.abs() < 9e15)
        .map_or(0, |n| n as i64);
    let text = |key: &str| get(data, key).as_str().filter(|text| !text.is_empty());
    let still = text("still_path").map(|path| format!("{IMG_BASE}/w400{path}"));
    let runtime = Some(get(data, "runtime")).filter(|n| n.as_f64().is_some_and(|n| n > 0.0));
    Some(json!({
        "number": number,
        "name": text("name"),
        "overview": text("overview"),
        "still": still,
        "runtime": runtime,
        "airDate": text("air_date"),
    }))
}

/// How many seasons TMDB lists; Some(None): it names no number. None: no answer.
pub async fn count<W: Web>(web: &W, show: i64) -> Option<Option<i64>> {
    match web.tmdb(&format!("/tv/{show}?language=en-US")).await {
        Said::Json(data) => Some(season_count_of(&data).flatten()),
        Said::Missing | Said::NoAnswer => None,
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::testing::{NOW, Stand, away};

    #[tokio::test]
    async fn a_season_is_kept_as_node_keeps_it() {
        let season = |n: i64| format!("/tv/7/season/{n}?language=en-US");
        let answers = [
            json!({ "ask": season(1), "json": { "episodes": [
                { "episode_number": 1, "name": "Zażółć", "overview": "", "still_path": "/a.jpg", "runtime": 45, "air_date": "2018-01-01" },
                { "episode_number": "2", "name": null, "overview": "Two", "still_path": null, "runtime": 0, "air_date": "" },
                { "name": "No number" },
            ] } }),
            json!({ "ask": season(2), "json": { "episodes": [] } }),
            json!({ "ask": season(3), "json": { "id": 5 } }),
            json!({ "ask": season(4), "status": 404 }),
            json!({ "ask": season(6), "json": { "episodes": [null] } }),
        ];
        let web = Stand::new(NOW, &answers, Some(away()));
        let first = concat!(
            r#"[{"number":1,"name":"Zażółć","overview":null,"still":"https://image.tmdb.org/t/p/w400/a.jpg","runtime":45,"airDate":"2018-01-01"},"#,
            r#"{"number":2,"name":null,"overview":"Two","still":null,"runtime":null,"airDate":null},"#,
            r#"{"number":0,"name":"No number","overview":null,"still":null,"runtime":null,"airDate":null}]"#
        );
        let first: Value = serde_json::from_str(first).unwrap();
        let got = episodes(&web, 7, 1).await.unwrap().unwrap();
        assert_eq!(serde_json::from_str::<Value>(&got).unwrap(), first);
        for (n, want) in [
            (2, Some(None)),
            (3, Some(None)),
            (4, Some(None)),
            (5, None),
            (6, None),
        ] {
            assert_eq!(episodes(&web, 7, n).await, want, "season {n}");
        }
    }

    #[tokio::test]
    async fn seasons_are_counted() {
        let show = |n: i64| format!("/tv/{n}?language=en-US");
        let answers = [
            json!({ "ask": show(1), "json": { "number_of_seasons": 7 } }),
            json!({ "ask": show(2), "json": { "number_of_seasons": 0 } }),
            json!({ "ask": show(3), "status": 404 }),
        ];
        let web = Stand::new(NOW, &answers, Some(away()));
        for (n, want) in [(1, Some(Some(7))), (2, Some(None)), (3, None), (4, None)] {
            assert_eq!(count(&web, n).await, want, "show {n}");
        }
    }
}
