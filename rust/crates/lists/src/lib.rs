//! The provider's lists, kept and warmed: categories, films, series, channels and seasons, the refresh, the day's
//! catch-up, and the guide's download.

pub mod guide_download;
pub mod list_catchup;
pub mod list_day;
pub mod list_routes;
pub mod list_side;
pub mod list_warm;
pub mod provider_lists;

// The crates' modules by their old names, `crate::time` and so on (docs/rust-crates-plan.md).
use portalcast_base::{
    catalog_build_json, db, guide_choice, heavy_turn, js_json, local_time, log, provider_ids,
    provider_json, rust_switch, settings, time,
};
use portalcast_net::{list_source, list_store, outcome, provider_door, security};
use portalcast_provider::{
    provider_pace, provider_profile, provider_side, provider_values, provider_wire,
};
