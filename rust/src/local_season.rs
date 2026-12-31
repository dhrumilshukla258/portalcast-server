//! A season of My Library whose episodes TMDB was not asked for yet: asked for before the page is made, and kept, as
//! Node does it while it makes the page (src/content/tmdbEpisodes.ts seasonEpisodes). Without an answer the page
//! shows the episodes as the files name them, and the next view asks again.

use crate::catalog_route::{Asked, Catalog};
use crate::provider_door::{AskText, Door, Op, ProviderDoor};
use serde_json::json;
use std::sync::Arc;

/// Any request may be given; only one for such a season asks something.
pub async fn ask<C: AskText + Clone>(
    path: &str,
    query: Option<&str>,
    catalog: &Arc<Catalog>,
    calls: &C,
) {
    let season = Asked::read(path, query).and_then(|asked| asked.local_season());
    let Some((title, season)) = season else {
        return;
    };
    let catalog = catalog.clone();
    let look = tokio::task::spawn_blocking(move || {
        catalog.read(|conn, _| crate::local_titles::show_to_ask(conn, title, season))
    });
    if let Ok(Some(show)) = look.await {
        let args = json!({ "tmdbId": show, "season": season });
        // Whoever answers keeps it.
        Box::pin(Door(calls.clone()).ask_provider(Op::TmdbSeason, args)).await;
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::Value;
    use std::sync::Mutex;
    use std::time::Duration;

    #[derive(Clone, Default)]
    struct Calls(Arc<Mutex<Vec<Value>>>);

    impl AskText for Calls {
        async fn ask_text(
            &self,
            _: &'static str,
            message: Value,
            _: Duration,
        ) -> Result<String, String> {
            self.0.lock().unwrap().push(message);
            Ok(r#"{"ok":null}"#.into())
        }
    }

    #[tokio::test]
    async fn only_a_season_tmdb_was_not_asked_for_is_asked_for() {
        let name = format!("pc-local-season-{}", std::process::id());
        let folder = crate::db::test_folder().join(name);
        std::fs::create_dir_all(&folder).unwrap();
        let database = folder.join("database.db");
        let c = crate::db::for_tests(&database);
        c.execute_batch(include_str!("../schema/schema.sql"))
            .unwrap();
        c.execute_batch(
            "INSERT INTO content_meta (id, type, name, tmdbId, createdAt, updatedAt) VALUES
                 ('series_L5', 'series', 'Glass Meridian', 77, '', ''), ('series_L6', 'series', 'Paper Comet', NULL, '', '');
             INSERT INTO media_files (id, itemId, season, episode, createdAt, updatedAt) VALUES
                 (1, 5, 1, 1, '', ''), (2, 5, 2, 1, '', ''), (3, 5, NULL, 3, '', ''), (4, 5, 0, 1, '', ''), (5, 6, 1, 1, '', '');
             INSERT INTO media_files (id, itemId, season, episode, missingSince, createdAt, updatedAt) VALUES (6, 5, 4, 1, '2026', '', '');
             INSERT INTO xtream_cache (key, value) VALUES ('tmdb_tv_season_77_2', '{\"_none\":true}');",
        )
        .unwrap();
        let catalog = Arc::new(Catalog::new(database));
        for (query, want) in [
            ("movieId=L5&seasonId=L5S1", true),
            // Asked for before, no such episodes here, specials, a show TMDB does not know, no season.
            ("movieId=L5&seasonId=L5S2", false),
            ("movieId=L5&seasonId=L5S3", false),
            ("movieId=L5&seasonId=L5S4", false),
            ("movieId=L5&seasonId=L5S0", false),
            ("movieId=L6&seasonId=L6S1", false),
            ("movieId=L5", false),
            ("movieId=5&seasonId=1", false),
        ] {
            let calls = Calls::default();
            ask("/api/v2/series", Some(query), &catalog, &calls).await;
            let asked = calls.0.lock().unwrap().clone();
            let question = json!({ "op": "tmdb_season", "args": { "tmdbId": 77, "season": 1 } });
            let want: Vec<Value> = want.then_some(question).into_iter().collect();
            assert_eq!(asked, want, "{query}");
        }
        drop((c, catalog));
        let _ = std::fs::remove_dir_all(folder);
    }
}
