//! Admin: the pages an admin sees and what they change, the broken-stream rules, the figures (admin_desk, which joins them with the lists and the titles' side, stays in the program).

pub mod admin;
pub mod admin_content;
pub mod admin_libraries;
pub mod admin_overview;
pub mod admin_profiles;
pub mod admin_security;
pub mod admin_settings;
pub mod admin_titles;
pub mod admin_users;
pub mod channel_logos;
pub mod custom_art;
pub mod failure_rows;
pub mod multipart;
pub mod node_news;
pub mod owner_notices;
pub mod portal_figures;
pub mod portal_health;
pub mod profile_secrets;
pub mod stream_failures;
pub mod title_words;

// The crates' modules by their old names, `crate::time` and so on (docs/rust-crates-plan.md).
use portalcast_accounts::{accounts_write, auth, jellyfin, live_connection, mail};
use portalcast_base::{
    body, channel_order, client_ip, crypto, db, guide_choice, js_json, log, query, secret,
    setting_list, settings, sniff_image, time, title_clean,
};
#[cfg(test)]
use portalcast_base::{local_time, password};
use portalcast_catalog::{answer_version, catalog_groups, catalog_page, local_art, override_store};
use portalcast_library::{jellyfin_sync, library_probe, library_scan};
use portalcast_lists::{list_routes, list_side};
use portalcast_media::{jellyfin_relay, local_files};
use portalcast_net::{
    api, list_source, list_store, outcome, route_gate, security, stream_tokens, tmdb_http,
    upstream, viewer, watching,
};
#[cfg(test)]
use portalcast_net::{provider_door, stream_events};
use portalcast_provider::provider_side;
use portalcast_titles::{
    enrich_run, enrich_sources, imdb_match, match_fix, match_rules, title_store,
};
use portalcast_tv::guide;
#[cfg(test)]
use portalcast_upkeep::poster_prefill;
use portalcast_upkeep::{catalog_keeper, jobs};
