//! What the catalog is read from: its packed file, the lists and pages of movies and series, cards, My Library, a title's
//! details, the viewer's progress, and the version an answer carries.

pub mod answer_version;
pub mod cards;
pub mod catalog_all;
pub mod catalog_category;
pub mod catalog_changed;
pub mod catalog_file;
pub mod catalog_groups;
pub mod catalog_page;
pub mod catalog_route;
pub mod catalog_search;
pub mod episode_info;
pub mod local_art;
pub mod local_titles;
pub mod override_store;
pub mod progress;
pub mod season_merge;
pub mod title_details;

// The crates' modules by their old names, `crate::time` and so on (docs/rust-crates-plan.md).
#[cfg(any(test, feature = "testing"))]
use portalcast_base::db;
use portalcast_base::{
    home_names, js_json, left_to_node, md5, rust_switch, sealed_cmd, secret, settings, time,
    title_clean,
};
use portalcast_net::{api, outcome, viewer};
