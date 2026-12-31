//! What Node was asked or told about titles, where there is no Node (alone.rs): a season of TMDB nobody opened yet,
//! an admin's changed title words, a Jellyfin server that was set.

use super::*;
use crate::tmdb_http::Said as Tmdb;

/// Saving both of Jellyfin's settings starts one scan (library/scanner.ts).
const JELLYFIN_SETTLES: Duration = Duration::from_secs(3);

impl TitleSide {
    /// Takes what was said to Node, once the answer stamp has the change. None: it asks for nothing of titles.
    pub async fn without_node(self: &Arc<Self>, path: &str, message: &Value) -> Option<String> {
        match path {
            "/__front/provider" if message["op"] == "tmdb_season" => {
                let args = &message["args"];
                let (show, season) = (args["tmdbId"].as_i64()?, args["season"].as_i64()?);
                let asked =
                    self.apart(move |me| Box::pin(async move { me.season(show, season).await }));
                return Some(json!({ "ok": asked.await.flatten() }).to_string());
            }
            "/__front/profile-changed" => self.words_changed(),
            "/__front/setting-saved" => {
                if let Some("jellyfinUrl" | "jellyfinApiKey") = message["key"].as_str() {
                    self.jellyfin_changed();
                }
            }
            _ => {}
        }
        None
    }

    /// tmdbEpisodes.ts seasonEpisodes, after its look at what is kept. Without an answer nothing is kept: the next
    /// view asks again.
    async fn season(&self, show: i64, season: i64) -> Option<Vec<Value>> {
        let path = format!("/tv/{show}/season/{season}?language=en-US");
        let episodes = match self.web().tmdb(&path).await {
            Tmdb::Json(data) => episodes_of(&data),
            Tmdb::Missing => None,
            Tmdb::NoAnswer => return None,
        };
        let kept = match &episodes {
            Some(episodes) => json!(episodes),
            None => json!({ "_none": true }),
        };
        let (key, kept) = (format!("{SEASONS}{show}_{season}"), kept.to_string());
        let write = move |c: &Connection| {
            list_store::write(c, &key, &kept, now_ms()).map(|_| Value::from(true))
        };
        if let Err(why) = self.writes(write).await {
            log("season_not_kept", why);
        }
        episodes
    }

    /// titleWords.ts applyActiveProfileWords: another profile, or its words were saved.
    fn words_changed(self: &Arc<Self>) {
        let stamp = self.given.stamps.get();
        let Some(now) = stamp.and_then(|stamp| stamp.title_words) else {
            return;
        };
        let changed: Vec<String> = {
            let mut words = locked(&self.words);
            if words.used == now {
                return;
            }
            let before = std::mem::replace(&mut words.used, now.clone());
            let both = before.iter().chain(&now);
            both.flat_map(|edits| edits.words())
                .map(String::from)
                .collect()
        };
        self.reclean(changed);
    }

    fn jellyfin_changed(self: &Arc<Self>) {
        let mine = self.jellyfin_saves.fetch_add(1, Ordering::AcqRel) + 1;
        let me = self.clone();
        self.go(async move {
            tokio::time::sleep(JELLYFIN_SETTLES).await;
            let settings = me.given.security.settings();
            let (url, key) = (
                settings.text("jellyfinUrl"),
                settings.text("jellyfinApiKey"),
            );
            let is_set = crate::jellyfin::base_url(url, key).is_some();
            if is_set && me.jellyfin_saves.load(Ordering::Acquire) == mine {
                me.want_scan(None);
            }
        });
    }
}

/// tmdb.ts fetchTvSeasonAsked: the episodes as they are kept. None: TMDB has none.
fn episodes_of(data: &Value) -> Option<Vec<Value>> {
    let text = |value: &Value| {
        let text = value.as_str().filter(|text| !text.is_empty());
        text.map(String::from)
    };
    let episode = |e: &Value| {
        let still =
            text(&e["still_path"]).map(|path| format!("{}/w400{path}", admin_titles::IMAGES));
        let runtime = Some(&e["runtime"]).filter(|m| m.as_f64().is_some_and(|m| m > 0.0));
        json!({
            "number": e["episode_number"].as_i64().unwrap_or(0),
            "name": text(&e["name"]),
            "overview": text(&e["overview"]),
            "still": still,
            "runtime": runtime,
            "airDate": text(&e["air_date"]),
        })
    };
    let episodes: Vec<Value> = data["episodes"].as_array()?.iter().map(episode).collect();
    (!episodes.is_empty()).then_some(episodes)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_season_is_kept_as_node_keeps_it() {
        let data = json!({ "episodes": [
            { "episode_number": 1, "name": "Dawn", "overview": "", "still_path": "/a.jpg", "runtime": 41, "air_date": "2024-01-02" },
            { "episode_number": null, "name": null, "still_path": null, "runtime": 0, "air_date": "" },
        ] });
        let want = json!([
            { "number": 1, "name": "Dawn", "overview": null, "still": "https://image.tmdb.org/t/p/w400/a.jpg", "runtime": 41, "airDate": "2024-01-02" },
            { "number": 0, "name": null, "overview": null, "still": null, "runtime": null, "airDate": null },
        ]);
        assert_eq!(episodes_of(&data).map(Value::from), Some(want));
        for none in [json!({}), json!({ "episodes": [] }), json!(null)] {
            assert_eq!(episodes_of(&none), None);
        }
    }
}
