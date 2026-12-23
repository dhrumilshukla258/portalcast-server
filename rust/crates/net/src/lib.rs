//! The network, and what every answer is made with: requests to others, streams, the gate, the answer stamp.

pub mod api;
pub mod engine_polling;
pub mod hapi_bytes;
pub mod home_version;
pub mod http_out;
pub mod list_source;
pub mod list_store;
pub mod open_streams;
pub mod outbound_way;
pub mod outcome;
pub mod provider_door;
pub mod route_gate;
pub mod security;
pub mod small_facts;
pub mod stream_events;
pub mod stream_playlist;
pub mod stream_relay;
pub mod stream_tokens;
#[cfg(any(test, feature = "testing"))]
pub mod testing;
pub mod tls_listener;
pub mod tmdb_http;
pub mod upstream;
pub mod viewer;
pub mod watching;

// The crates' modules by their old names, `crate::time` and so on (docs/rust-crates-plan.md).
#[cfg(any(test, feature = "testing"))]
use portalcast_base::crypto;
use portalcast_base::{
    access_log, body, client_ip, env_file, hygiene, log, private_address, secret, settings, time,
    title_clean, web_app,
};
