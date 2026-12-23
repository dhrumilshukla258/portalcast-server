//! What titles are made of: the rules that match names and ids, the IMDb and TMDB data, the catalog snapshot build,
//! the names and notes of the library's files.

pub mod catalog_build;
pub mod catalog_build_store;
pub mod imdb_build;
pub mod imdb_match;
pub mod library_names;
pub mod library_nfo;
pub mod match_rules;
#[cfg(any(test, feature = "testing"))]
pub mod testing;
pub mod title_people;
pub mod tmdb_meta;

// The crates' modules by their old names, `crate::time` and so on (docs/rust-crates-plan.md).
#[cfg(test)]
use portalcast_base::db;
use portalcast_base::{
    catalog_build_json, js_json, js_number, kind, left_to_node, search_fold, settings, time,
    title_clean,
};
use portalcast_net::upstream;
