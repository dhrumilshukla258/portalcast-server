//! Discover and Home: the browse index and its routes, people, similar titles, Home's facts, themes and rows, and the
//! online lists (trending, charts) they read.

pub mod discover_index;
pub mod discover_route;
pub mod home;
pub mod home_facts;
pub mod home_themes;
#[cfg(test)]
mod local_titles_tests;
pub mod online_lists;
pub mod people_search;
pub mod person;
pub mod similar;
mod stored_rows;

// The crates' modules by their old names, `crate::time` and so on (docs/rust-crates-plan.md).
#[cfg(test)]
use portalcast_base::secret;
use portalcast_base::{
    db, home_names, js_json, js_math, left_to_node, log, rust_switch, time, title_clean,
};
#[cfg(test)]
use portalcast_catalog::title_details;
use portalcast_catalog::{
    cards, catalog_file, catalog_groups, catalog_page, catalog_route, catalog_search, progress,
};
use portalcast_net::{outcome, tmdb_http, upstream, viewer};
