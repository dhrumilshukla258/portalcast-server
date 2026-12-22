//! The PortalCast server in Rust (docs/rust-server-plan.md). The front door. It holds
//! the public port and forwards every request to the Node server it starts as a child; areas
//! move from Node to Rust one at a time behind it.

mod account;
mod accounts_write;
mod answer_version;
mod api;
mod auth;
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
mod cleanup;
mod control;
mod discover_index;
mod discover_route;
mod engine_polling;
mod enrich_fixups;
mod enrich_run;
mod enrich_sources;
mod episode_info;
mod front;
mod google;
mod guide;
mod guide_download;
mod hapi_bytes;
mod home;
mod home_facts;
mod home_themes;
mod home_version;
mod http_out;
mod image_cache;
mod image_relay;
mod imdb_build;
mod imdb_match;
mod jellyfin;
mod jellyfin_relay;
mod jellyfin_sync;
mod jobs;
mod library_names;
mod library_nfo;
mod library_probe;
mod library_scan;
mod list_catchup;
mod list_day;
mod list_routes;
mod list_source;
mod list_store;
mod list_warm;
mod live;
mod live_channel;
mod live_connection;
mod live_portal;
mod live_segments;
mod local_art;
mod local_files;
mod local_images;
mod local_titles;
mod mail;
mod match_fix;
mod match_rules;
mod media_info;
mod media_probe;
mod online_lists;
mod people_jobs;
mod people_search;
mod person;
mod play_link;
mod poster_prefill;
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
mod route_gate;
mod season_merge;
mod security;
mod sign_in_page;
mod similar;
mod small_routes;
mod sports;
mod sports_fetch;
mod sports_leagues;
mod sports_match;
mod sports_skip;
mod stream_events;
mod stream_playlist;
mod stream_relay;
mod stream_tokens;
mod subtitle_accounts;
mod subtitle_choices;
mod subtitle_search;
mod subtitle_text;
mod subtitles;
mod title_details;
mod title_open;
mod title_people;
mod title_store;
mod tmdb_http;
mod tmdb_meta;
mod upstream;
mod viewer;
mod viewer_writes;

// The crates' modules by their old names, `crate::time` and so on (docs/rust-crates-plan.md).
use portalcast_base::{
    access_log, backup, body, catalog_build_json, channel_order, client_ip, crypto, db, env_file,
    home_names, hygiene, integrity, js_json, js_math, left_to_node, local_time, md5, password,
    private_address, provider_ids, provider_json, schema, sealed_cmd, secret, settings,
    sniff_image, time, title_clean, web_app,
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
    front::run()
}
