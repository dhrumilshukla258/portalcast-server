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
mod answer_version;
mod cards;
mod catalog_all;
mod catalog_build;
mod catalog_build_store;
mod catalog_category;
mod catalog_changed;
mod catalog_file;
mod catalog_groups;
mod catalog_keeper;
mod catalog_page;
mod catalog_route;
mod catalog_search;
mod catalog_triggers;
mod channel_list;
mod channel_logos;
mod cleanup;
mod control;
mod custom_art;
mod discover_index;
mod discover_route;
mod downloads;
mod enrich_fixups;
mod enrich_run;
mod enrich_sources;
mod episode_info;
mod failure_rows;
mod front;
mod guide;
mod guide_choice;
mod guide_download;
mod home;
mod home_facts;
mod home_themes;
mod imdb_build;
mod imdb_match;
mod jellyfin_sync;
mod jobs;
mod launch;
mod library_names;
mod library_nfo;
mod library_probe;
mod library_scan;
mod list_catchup;
mod list_day;
mod list_routes;
mod list_side;
mod list_source;
mod list_store;
mod list_warm;
mod local_art;
mod local_titles;
mod match_fix;
mod match_rules;
mod multipart;
mod online_lists;
mod override_store;
mod people_jobs;
mod people_search;
mod person;
mod play_link;
mod portal_figures;
mod portal_health;
mod poster_prefill;
mod profile_secrets;
mod progress;
mod provider_brake;
mod provider_counts;
mod provider_door;
mod provider_downloads;
mod provider_http;
mod provider_m3u;
mod provider_m3u_parse;
mod provider_pace;
mod provider_profile;
mod provider_side;
mod provider_stalker;
mod provider_values;
mod provider_wire;
mod provider_xmltv;
mod provider_xtream;
mod season_merge;
mod similar;
mod small_routes;
mod sports;
mod sports_fetch;
mod sports_leagues;
mod sports_match;
mod sports_skip;
mod start_up;
mod storage_steps;
mod stream_failures;
mod title_details;
mod title_open;
mod title_people;
mod title_side;
mod title_store;
mod title_words;
mod tmdb_meta;

// The crates' modules by their old names, `crate::time` and so on (docs/rust-crates-plan.md).
use portalcast_accounts::{
    account, accounts_write, auth, google, jellyfin, live_connection, mail, media_info,
    sign_in_page, viewer_writes,
};
use portalcast_base::{
    access_log, backup, body, catalog_build_json, channel_order, client_ip, crypto, db, env_file,
    home_names, hygiene, integrity, js_json, js_math, left_to_node, local_time, log, md5, password,
    private_address, provider_ids, provider_json, schema, sealed_cmd, secret, setting_list,
    settings, sniff_image, time, title_clean, web_app,
};
use portalcast_media::{
    image_cache, image_relay, jellyfin_relay, live, live_portal, local_files, local_hls,
    local_images, media_probe, subtitle_accounts, subtitle_choices, subtitle_search, subtitles,
};
use portalcast_net::{
    api, hapi_bytes, home_version, outbound_way, route_gate, security, stream_events, stream_relay,
    stream_tokens, tls_listener, tmdb_http, upstream, viewer, watching,
};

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
