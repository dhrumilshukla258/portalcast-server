//! A title opened and played: what its page and files hold, the link a player is given, the downloads.

pub mod downloads;
pub mod play_link;
pub mod title_open;

// The crates' modules by their old names, `crate::time` and so on (docs/rust-crates-plan.md).
#[cfg(test)]
use portalcast_base::md5;
use portalcast_base::{
    body, db, js_json, left_to_node, log, rust_switch, sealed_cmd, secret, settings, time,
    title_clean,
};
use portalcast_catalog::{
    catalog_all, catalog_changed, catalog_groups, catalog_page, catalog_route, episode_info,
    season_merge,
};
use portalcast_media::{live_portal, local_files, media_probe};
use portalcast_net::{
    api, hapi_bytes, outcome, provider_door, stream_events, stream_playlist, stream_relay,
    stream_tokens, upstream,
};
use portalcast_provider::{provider_downloads, provider_side, provider_stalker};
