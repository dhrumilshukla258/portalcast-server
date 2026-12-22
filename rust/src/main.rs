//! The PortalCast server in Rust (docs/rust-server-plan.md). The front door. It holds
//! the public port and forwards every request to the Node server it starts as a child; areas
//! move from Node to Rust one at a time behind it.

mod access_log;
mod account;
mod api;
mod auth;
mod backup;
mod body;
mod cards;
mod catalog_all;
mod catalog_build;
mod catalog_build_json;
mod catalog_build_store;
mod catalog_category;
mod catalog_changed;
mod catalog_file;
mod catalog_groups;
mod catalog_page;
mod catalog_route;
mod catalog_search;
mod channel_list;
mod channel_order;
mod cleanup;
mod client_ip;
mod control;
mod crypto;
mod db;
mod discover_index;
mod discover_route;
mod episode_info;
mod front;
mod google;
mod guide;
mod hapi_bytes;
mod home;
mod home_facts;
mod home_names;
mod home_themes;
mod home_version;
mod http_out;
mod hygiene;
mod image_cache;
mod image_relay;
mod jellyfin;
mod jellyfin_relay;
mod js_json;
mod js_math;
mod left_to_node;
mod live;
mod live_channel;
mod live_portal;
mod live_segments;
mod local_art;
mod local_files;
mod local_images;
mod local_titles;
mod md5;
mod media_info;
mod media_probe;
mod password;
mod people_search;
mod person;
mod play_link;
mod private_address;
mod progress;
mod provider_brake;
mod provider_counts;
mod provider_door;
mod provider_http;
mod provider_ids;
mod provider_json;
mod provider_pace;
mod provider_profile;
mod provider_stalker;
mod provider_values;
mod provider_wire;
mod provider_xtream;
mod route_gate;
mod schema;
mod sealed_cmd;
mod season_merge;
mod secret;
mod security;
mod settings;
mod sign_in_page;
mod similar;
mod small_routes;
mod sniff_image;
mod sports;
mod sports_leagues;
mod sports_match;
mod stream_events;
mod stream_playlist;
mod stream_relay;
mod stream_tokens;
mod subtitle_accounts;
mod subtitle_choices;
mod subtitle_search;
mod subtitle_text;
mod subtitles;
mod time;
mod title_clean;
mod title_details;
mod title_open;
mod upstream;
mod viewer;
mod viewer_writes;
mod web_app;

fn main() -> std::process::ExitCode {
    // Node starts this program again for one catalog build (catalog/buildProcess.ts).
    if std::env::args().nth(1).as_deref() == Some("catalog-build") {
        return catalog_build::run();
    }
    front::run()
}
