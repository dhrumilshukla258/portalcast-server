//! local_titles.rs and the routes of the catalog and of Discover, together: every case in
//! rust/tests/cases/local-titles.json (Node's own routes), and a change in the library seen by the next search.

use crate::catalog_page::ImageCtx;
use crate::catalog_route::tests::{difference, install};
use crate::catalog_route::{self, Catalog};
use crate::discover_route::{self, Discover};
use crate::home_facts::Online;
use crate::left_to_node::why;
use crate::secret::Secret;
use crate::title_details;
use hyper::Method;
use hyper::header::{HeaderMap, HeaderName, HeaderValue};
use serde_json::Value;
use std::collections::HashMap;
use std::path::PathBuf;
use std::sync::Arc;

struct Recorded {
    data: Value,
    secret: Secret,
    catalog: Catalog,
    folder: PathBuf,
}

impl Recorded {
    fn new(name: &str) -> Recorded {
        let cases = portalcast_base::testing::cases();
        let text = std::fs::read_to_string(cases.join("local-titles.json")).unwrap();
        let mut data: Value = serde_json::from_str(&text).unwrap();
        // The recording calls xtream_cache's `key` a name, for the secrets scan's sake.
        for state in data["states"].as_array_mut().unwrap() {
            let cache = state["tables"].get_mut("xtream_cache");
            for row in cache.and_then(Value::as_array_mut).into_iter().flatten() {
                let key = row.as_object_mut().unwrap().remove("name").unwrap();
                row["key"] = key;
            }
        }
        let folder =
            crate::db::test_folder().join(format!("pc-local-titles-{}-{name}", std::process::id()));
        let snapshot = cases
            .join("local-titles")
            .join(data["file"].as_str().unwrap());
        let database = install(&folder, &snapshot, &data["states"][0]["tables"]);
        let catalog = Catalog::new(database);
        assert!(catalog.refresh().unwrap().is_some());
        Recorded {
            secret: Secret::from_value(data["secret"].as_str().unwrap()),
            data,
            catalog,
            folder,
        }
    }

    /// A second connection writes, as Node does.
    fn write(&self, sql: &str) {
        let conn = crate::db::for_tests(self.folder.join("database.db"));
        conn.execute_batch(sql).unwrap();
    }

    /// The answer, and whether an app may keep it for a year.
    fn answer(&self, discover: &Discover, case: &Value) -> Option<(String, bool)> {
        let url = case["url"].as_str().unwrap();
        let (path, query) = match url.split_once('?') {
            Some((path, query)) => (path, Some(query)),
            None => (url, None),
        };
        let mut headers = HeaderMap::new();
        headers.insert("host", HeaderValue::from_static("tv.example.invalid:3000"));
        for (name, value) in case["headers"].as_object().into_iter().flatten() {
            headers.insert(
                HeaderName::from_bytes(name.as_bytes()).unwrap(),
                HeaderValue::from_str(value.as_str().unwrap()).unwrap(),
            );
        }
        let origin = catalog_route::origin(case["publicBaseUrl"].as_str().unwrap(), &headers)?;
        let images = ImageCtx {
            origin: &origin,
            secret: &self.secret,
            image_cache: case["imageCacheGb"].as_f64().unwrap() > 0.0,
        };
        let version = self.data["catalogVersion"].as_str();
        let now_ms = self.data["nowMs"].as_u64().unwrap();
        if path == "/api/v2/movies" || path == "/api/v2/series" {
            let asked = catalog_route::Asked::read(path, query)?;
            let ctx = catalog_route::Ctx {
                origin: &origin,
                secret: &self.secret,
                image_cache: images.image_cache,
                series_flag: "is_series",
                title_words: None,
                is_portal: self.data["isPortal"].as_bool().unwrap(),
                now_ms,
            };
            let outcome = self.catalog.answer(&asked, &ctx)?;
            return Some((outcome.json, asked.pins_at() == version));
        }
        if let Some(asked) = title_details::Asked::read(path, query) {
            let outcome = self.catalog.details(&asked, &images)?;
            return Some((outcome.json, asked.pins_at() == version));
        }
        let asked = discover_route::Asked::read(&Method::GET, path, query)?;
        let ctx = discover_route::Ctx {
            wanted: std::cell::RefCell::default(),
            images,
            title_words: None,
            logos: &HashMap::new(),
            live: &[],
            user: case["user"].as_i64().unwrap(),
            home_version: None,
            online: None,
            now_ms,
            is_person_asked: false,
        };
        let (outcome, current) = discover.answer(&self.catalog, &asked, &ctx)?;
        if !current {
            return why("not_current"); // made from an older state of the database
        }
        Some((outcome.json, asked.pins_at() == version))
    }
}

impl Drop for Recorded {
    fn drop(&mut self) {
        self.catalog.close();
        let _ = std::fs::remove_dir_all(&self.folder);
    }
}

#[test]
fn answers_match_nodes_routes() {
    let mut recorded = Recorded::new("routes");
    let states = recorded.data["states"].as_array().unwrap().clone();
    let mut tables = states[0]["tables"].clone();
    let (mut answered, mut left) = (0, 0);
    // Every mismatch, told together at the end.
    let mut wrong: Vec<String> = Vec::new();
    for (i, state) in states.iter().enumerate() {
        let name = state["name"].as_str().unwrap();
        if i > 0 {
            // A later state holds only the tables that changed.
            for (table, rows) in state["tables"].as_object().unwrap() {
                tables[table] = rows.clone();
            }
            recorded.catalog.close();
            let snapshot = portalcast_base::testing::cases()
                .join("local-titles")
                .join(recorded.data["file"].as_str().unwrap());
            let database = install(&recorded.folder, &snapshot, &tables);
            recorded.catalog = Catalog::new(database);
            assert!(recorded.catalog.refresh().unwrap().is_some(), "{name}");
        }
        let discover = Discover::default();
        let made = discover.refresh(&recorded.catalog, None, None);
        if !made.iter().any(|(what, _)| *what == "discover_index") {
            wrong.push(format!("{name}: no Discover index"));
        }
        for case in state["cases"].as_array().unwrap() {
            let label = format!("{name}: {}", case["url"].as_str().unwrap());
            let (got, reason) = crate::left_to_node::watched(|| recorded.answer(&discover, case));
            let Some((json, year)) = got else {
                if case["node"] != true {
                    wrong.push(format!("{label}: left to Node, {reason}"));
                }
                left += 1;
                continue;
            };
            if case["node"] == true {
                wrong.push(format!("{label}: not left to Node"));
                continue;
            }
            let want = case["body"].as_str().unwrap();
            if json != want {
                wrong.push(format!("{label}: {}", difference(&json, want)));
            }
            if case["year"] != year {
                wrong.push(format!("{label}: for a year is {} in Node", case["year"]));
            }
            answered += 1;
        }
    }
    assert!(wrong.is_empty(), "{}\n{}", wrong.len(), wrong.join("\n"));
    assert!(
        answered >= 155 && left >= 7,
        "{answered} answered, {left} left"
    );
}

/// The lists' titles are looked up for new names, with a rest between; a Home made without them is kept for a
/// year by no app, and here until a look-up gives other titles.
#[test]
fn the_lists_titles_are_looked_up_beside_the_viewer() {
    let recorded = Recorded::new("names");
    let now_ms = recorded.data["nowMs"].as_u64().unwrap();
    let lists = |name: &str| {
        let names: Vec<_> = [name].into_iter().filter(|n| !n.is_empty()).collect();
        let names: Vec<_> = names.iter().map(|n| ["movie", *n]).collect();
        let chart = serde_json::json!({
            "key": "netflix:US", "title": "Top 10", "tmdb": [], "names": names,
        });
        let message = serde_json::json!({
            "tzOffsetMin": 0, "chartCountry": "US",
            "trending": { "at": now_ms, "value": null },
            "netflix": { "at": now_ms, "lists": { "US": chart } },
            "countries": { "US": { "at": now_ms, "lists": [] } },
            "onAir": { "at": now_ms, "list": null },
        });
        Arc::new(Online::from_json(&message).unwrap())
    };
    let discover = Discover::default();
    let refresh = |online: Option<&Arc<Online>>| {
        let made = discover.refresh(&recorded.catalog, None, online);
        made.iter().any(|(what, _)| *what == "home_names")
    };
    let logos = HashMap::new();
    // Whether an app may keep this Home for a year.
    let home = |online: &Arc<Online>, version: &str| {
        let asked = discover_route::Asked::read(&Method::GET, "/api/v2/home", None).unwrap();
        let ctx = discover_route::Ctx {
            wanted: std::cell::RefCell::default(),
            images: ImageCtx {
                origin: "http://tv.example.invalid",
                secret: &recorded.secret,
                image_cache: true,
            },
            title_words: None,
            logos: &logos,
            live: &[],
            user: 1,
            home_version: Some(version),
            online: Some(online.clone()),
            now_ms,
            is_person_asked: false,
        };
        discover.answer(&recorded.catalog, &asked, &ctx).unwrap().1
    };
    let (one, other) = (lists("Copper Lantern"), lists("Another Name"));
    assert!(!refresh(None));
    let kept = || discover.home_kept(1).unwrap();
    assert!(!home(&one, "v1"), "answered, and not to be kept");
    let none = lists("");
    assert!(!refresh(Some(&none)), "no names, no look-up");
    assert!(home(&none, "v0"), "nothing to look up");
    assert!(refresh(Some(&one)), "and no rest after it");
    assert!(home(&one, "v1"));

    // A title changed: the Home made with the names of before is kept here, and by no app.
    discover.names_are_old();
    assert!(!home(&one, "v2"));
    let made = kept();
    assert!(!home(&one, "v2"));
    assert!(Arc::ptr_eq(&made, &kept()), "not made again");
    discover.names_have_rested();
    assert!(refresh(Some(&one)));
    assert!(home(&one, "v2"));
    assert!(Arc::ptr_eq(&made, &kept()), "the same titles");
    discover.names_have_rested();
    assert!(!refresh(Some(&lists("Copper Lantern"))), "the same names");
    assert!(refresh(Some(&other)));
    assert!(home(&other, "v2"));
    assert!(!Arc::ptr_eq(&made, &kept()), "other titles");
    assert!(!refresh(Some(&one)), "not again so soon");
    discover.names_have_rested();
    assert!(refresh(Some(&one)));
}

#[test]
fn a_change_in_the_library_is_seen_by_the_next_search() {
    let recorded = Recorded::new("changes");
    let discover = Discover::default();
    let total = |search: &str| -> u64 {
        let case = serde_json::json!({
            "url": format!("/api/v2/movies?category=local&search={search}"),
            "publicBaseUrl": "", "imageCacheGb": 1, "user": 1,
        });
        let (json, _) = recorded.answer(&discover, &case).unwrap();
        serde_json::from_str::<Value>(&json).unwrap()["total_items"]
            .as_u64()
            .unwrap()
    };
    assert_eq!((total("lantern"), total("beacon")), (2, 0));
    // Dates as Node writes them: in a DATETIME column a bare "2027" becomes a number.
    const LATER: &str = "2027-01-01 10:00:00.000 +00:00";
    // Something else is written: the same list.
    recorded.write("UPDATE user_progress SET progress = 61");
    assert_eq!((total("lantern"), total("beacon")), (2, 0));
    recorded.write(&format!(
        "UPDATE local_items SET name = 'Beacon', updatedAt = '{LATER}' WHERE id = 2"
    ));
    assert_eq!((total("lantern"), total("beacon")), (1, 1));
    recorded.write(&format!("UPDATE content_meta SET trimmedName = 'Beacon Two', updatedAt = '{LATER}' WHERE id = 'movie_L1'"));
    assert_eq!((total("lantern"), total("beacon")), (0, 2));
    recorded.write(&format!(
        "UPDATE media_files SET missingSince = '{LATER}' WHERE itemId = 2"
    ));
    assert_eq!(total("beacon"), 1);
}
