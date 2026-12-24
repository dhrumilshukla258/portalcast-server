//! Live TV: the guide, the channel list, and Sports.

pub mod channel_list;
pub mod guide;
pub mod sports;
pub mod sports_fetch;
pub mod sports_leagues;
pub mod sports_match;
pub mod sports_skip;

// The crates' modules by their old names, `crate::time` and so on (docs/rust-crates-plan.md).
use portalcast_base::{
    body, channel_order, db, guide_choice, hygiene, js_json, log, private_address, rust_switch,
    secret, settings, time, web_app,
};
#[cfg(test)]
use portalcast_catalog::override_store;
use portalcast_catalog::{catalog_groups, catalog_page, catalog_route};
use portalcast_net::{api, stream_tokens, tmdb_http, upstream};
