//! What Node was asked or told about titles, where there is no Node (alone.rs): a season of TMDB nobody opened yet,
//! an admin's changed title words, a Jellyfin server that was set.

use super::*;

/// Saving both of Jellyfin's settings starts one scan (library/scanner.ts).
const JELLYFIN_SETTLES: Duration = Duration::from_secs(3);

impl TitleSide {
    /// Takes what was said to Node, once the answer stamp has the change. None: it asks for nothing of titles.
    pub async fn without_node(self: &Arc<Self>, path: &str, message: &Value) -> Option<String> {
        match path {
            "/__front/provider" => return self.of_tmdb(message).await?.ok(),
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
