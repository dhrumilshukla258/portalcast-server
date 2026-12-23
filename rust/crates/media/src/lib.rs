//! What is played and shown: live channels, films of the library and of Jellyfin, pictures, subtitles.

pub mod ffmpeg_slots;
pub mod image_cache;
pub mod image_relay;
pub mod jellyfin_relay;
pub mod live;
pub mod live_channel;
pub mod live_portal;
pub mod live_segments;
pub mod local_files;
pub mod local_hls;
pub mod local_images;
pub mod media_probe;
mod picture_notes;
pub mod picture_sizes;
pub mod subtitle_accounts;
pub mod subtitle_choices;
pub mod subtitle_search;
pub mod subtitle_text;
pub mod subtitles;
#[cfg(any(test, feature = "testing"))]
pub mod testing;

// The crates' modules by their old names, `crate::time` and so on (docs/rust-crates-plan.md).
use portalcast_base::{
    access_log, body, crypto, db, home_names, js_json, log, rust_switch, secret, settings,
    sniff_image, time, title_clean, web_app,
};
#[cfg(test)]
use portalcast_base::{private_address, schema};
use portalcast_net::{
    api, hapi_bytes, outbound_way, security, stream_events, stream_playlist, stream_relay,
    stream_tokens, upstream,
};
