//! The PortalCast server in Rust (docs/rust-server-plan.md). The front door. It holds
//! the public port and forwards every request to the Node server it starts as a child; areas
//! move from Node to Rust one at a time behind it.

mod admin;
mod admin_content;
mod admin_desk;
mod admin_libraries;
mod admin_overview;
mod admin_profiles;
mod admin_security;
mod admin_settings;
mod admin_titles;
mod admin_users;
mod alone;
mod catalog_keeper;
mod catalog_triggers;
mod channel_logos;
mod cleanup;
mod control;
mod custom_art;
mod downloads;
mod failure_rows;
mod front;
mod jellyfin_sync;
mod jobs;
mod launch;
mod library_probe;
mod library_scan;
mod multipart;
mod play_link;
mod portal_figures;
mod portal_health;
mod poster_prefill;
mod profile_secrets;
mod small_routes;
mod start_up;
mod storage_steps;
mod stream_failures;
mod title_open;
mod title_side;
mod title_words;

// The crates' modules by their old names, `crate::time` and so on (docs/rust-crates-plan.md).
use portalcast_accounts::{
    account, accounts_write, auth, google, jellyfin, live_connection, mail, media_info,
    sign_in_page, viewer_writes,
};
use portalcast_base::{
    access_log, backup, body, catalog_build_json, channel_order, client_ip, crypto, db, env_file,
    guide_choice, integrity, js_json, left_to_node, local_time, log, md5, password, provider_ids,
    provider_json, schema, sealed_cmd, secret, setting_list, settings, sniff_image, time,
    title_clean, web_app,
};
use portalcast_catalog::{
    answer_version, catalog_all, catalog_changed, catalog_groups, catalog_page, catalog_route,
    episode_info, local_art, override_store, season_merge, title_details,
};
use portalcast_discover::{discover_route, home_facts, online_lists};
use portalcast_lists::{list_routes, list_side, provider_lists};
use portalcast_media::{
    image_cache, image_relay, jellyfin_relay, live, live_portal, local_files, local_hls,
    local_images, media_probe, subtitle_accounts, subtitle_choices, subtitle_search, subtitles,
};
use portalcast_net::{
    api, hapi_bytes, home_version, list_source, list_store, outbound_way, provider_door,
    route_gate, security, stream_events, stream_relay, stream_tokens, tls_listener, tmdb_http,
    upstream, watching,
};
use portalcast_provider::{
    provider_counts, provider_downloads, provider_pace, provider_side, provider_stalker,
    provider_wire,
};
use portalcast_titles::{
    catalog_build, enrich_fixups, enrich_run, enrich_sources, imdb_build, imdb_match,
    library_names, library_nfo, match_fix, match_rules, people_jobs, title_people, title_store,
    tmdb_meta,
};
use portalcast_tv::{channel_list, guide, sports, sports_fetch, sports_leagues, sports_skip};

fn main() -> std::process::ExitCode {
    // Node starts this program again for one catalog build (catalog/buildProcess.ts).
    if std::env::args().nth(1).as_deref() == Some("catalog-build") {
        return catalog_build::run();
    }
    // Node's way back from the IMDb index build is RUST_LEAVE=imdb; the program is started by the weekly job.
    if std::env::args().nth(1).as_deref() == Some("imdb-build") {
        return imdb_build::run();
    }
    // What an installed package starts it with (launch.rs); without its options nothing.
    if let Some(code) = launch::take() {
        return code;
    }
    // Without Node: what only the .env file says is this program's too, before anything reads it.
    if let Some(code) = env_file::take() {
        return code;
    }
    front::run()
}
