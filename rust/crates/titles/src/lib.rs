//! What titles are made of: the rules that match names and ids, the IMDb and TMDB data, the catalog snapshot build,
//! the names and notes of the library's files.

pub mod catalog_build;
pub mod catalog_build_store;
pub mod enrich_fixups;
pub mod enrich_run;
pub mod enrich_sources;
pub mod imdb_build;
pub mod imdb_match;
pub mod library_names;
pub mod library_nfo;
pub mod match_fix;
pub mod match_rules;
pub mod people_jobs;
#[cfg(any(test, feature = "testing"))]
pub mod testing;
pub mod title_people;
pub mod title_store;
pub mod tmdb_meta;
pub mod tmdb_season;

// The crates' modules by their old names, `crate::time` and so on (docs/rust-crates-plan.md).
#[cfg(test)]
use portalcast_base::schema;
use portalcast_base::{
    catalog_build_json, db, heavy_turn, js_json, js_number, kind, left_to_node, local_time, log,
    provider_json, rust_switch, sealed_cmd, search_fold, secret, settings, time, title_clean,
};
#[cfg(test)]
use portalcast_net::provider_door;
use portalcast_net::{list_source, list_store, outbound_way, tmdb_http, upstream};
