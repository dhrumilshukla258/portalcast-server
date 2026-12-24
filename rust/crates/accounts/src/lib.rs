//! Who may come in: sign-in (password, Google, Jellyfin), TV pairing, refresh tokens, accounts and their writes, mail,
//! the viewer's own writes, the live connection.

pub mod account;
pub mod accounts_write;
pub mod auth;
pub mod first_sign_in;
pub mod google;
pub mod jellyfin;
pub mod live_connection;
pub mod mail;
pub mod media_info;
pub mod sign_in_page;
pub mod viewer_writes;

// The crates' modules by their old names, `crate::time` and so on (docs/rust-crates-plan.md).
use portalcast_base::{
    body, crypto, db, js_json, left_to_node, log, password, private_address, rust_switch,
    sealed_cmd, secret, settings, time,
};
use portalcast_net::{
    api, engine_polling, home_version, http_out, outbound_way, route_gate, viewer,
};
