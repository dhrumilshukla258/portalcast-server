//! The PortalCast server in Rust (docs/rust-server-plan.md). The front door. It holds
//! the public port and forwards every request to the Node server it starts as a child; areas
//! move from Node to Rust one at a time behind it.

mod access_log;
mod account;
mod api;
mod auth;
mod backup;
mod body;
mod catalog_all;
mod catalog_file;
mod catalog_groups;
mod catalog_page;
mod catalog_route;
mod catalog_search;
mod client_ip;
mod control;
mod crypto;
mod db;
mod front;
mod google;
mod http_out;
mod hygiene;
mod jellyfin;
mod js_json;
mod md5;
mod password;
mod route_gate;
mod schema;
mod secret;
mod security;
mod settings;
mod sign_in_page;
mod time;
mod title_clean;
mod title_details;
mod web_app;

fn main() -> std::process::ExitCode {
    front::run()
}
