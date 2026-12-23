//! What is asked of the providers: Stalker portals, Xtream, M3U playlists and guides, their pace, wire and session.

pub mod provider_brake;
pub mod provider_counts;
pub mod provider_downloads;
pub mod provider_http;
pub mod provider_m3u;
pub mod provider_m3u_parse;
pub mod provider_pace;
pub mod provider_profile;
pub mod provider_side;
pub mod provider_stalker;
pub mod provider_standing;
pub mod provider_values;
pub mod provider_wire;
pub mod provider_xmltv;
pub mod provider_xtream;

// The crates' modules by their old names, `crate::time` and so on (docs/rust-crates-plan.md).
use portalcast_base::{
    body, catalog_build_json, channel_order, crypto, db, log, provider_ids, provider_json,
    rust_switch, settings, time,
};
use portalcast_net::{outbound_way, provider_door, security, upstream};
