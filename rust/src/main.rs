//! The PortalCast server in Rust (docs/rust-server-plan.md). The front door. It holds
//! the public port and forwards every request to the Node server it starts as a child; areas
//! move from Node to Rust one at a time behind it.

mod admin_desk;
mod alone;
mod catalog_keeper;
mod catalog_triggers;
mod cleanup;
mod control;
mod downloads;
mod front;
mod jobs;
mod launch;
mod play_link;
mod poster_prefill;
mod small_routes;
mod start_up;
mod storage_steps;
mod title_open;
mod title_side;

// The crates' modules by their old names, `crate::time` and so on (docs/rust-crates-plan.md).
use portalcast_accounts::{
    account, accounts_write, auth, google, jellyfin, live_connection, mail, media_info,
    sign_in_page, viewer_writes,
};
use portalcast_admin::{
    admin, admin_content, admin_libraries, admin_overview, admin_profiles, admin_security,
    admin_settings, admin_titles, admin_users, failure_rows, portal_figures, portal_health,
    profile_secrets, stream_failures, title_words,
};
#[cfg(test)]
use portalcast_base::crypto;
use portalcast_base::{
    access_log, backup, body, db, env_file, integrity, js_json, left_to_node, local_time, log,
    password, schema, sealed_cmd, secret, settings, time, title_clean, web_app,
};
use portalcast_catalog::{
    answer_version, catalog_all, catalog_changed, catalog_groups, catalog_page, catalog_route,
    episode_info, override_store, season_merge, title_details,
};
use portalcast_discover::{discover_route, home_facts, online_lists};
use portalcast_library::{jellyfin_sync, library_probe, library_scan};
use portalcast_lists::{list_routes, list_side, provider_lists};
use portalcast_media::{
    image_cache, image_relay, live, live_portal, local_files, local_hls, media_probe,
    subtitle_accounts, subtitle_search, subtitles,
};
use portalcast_net::{
    api, hapi_bytes, home_version, list_source, list_store, outbound_way, provider_door,
    route_gate, security, stream_events, stream_relay, stream_tokens, tls_listener, tmdb_http,
    upstream, watching,
};
use portalcast_provider::{
    provider_downloads, provider_pace, provider_side, provider_stalker, provider_wire,
};
use portalcast_titles::{
    catalog_build, enrich_run, enrich_sources, imdb_build, imdb_match, people_jobs, title_store,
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
