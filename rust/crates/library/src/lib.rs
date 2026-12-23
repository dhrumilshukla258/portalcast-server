//! My Library's disks and Jellyfin, read into titles: the scan of the folders, the probe of a file, the sync of a
//! Jellyfin server. Over base, net, media and titles; the admin pages and the job that starts a scan stay in the program.

pub mod jellyfin_sync;
pub mod library_probe;
pub mod library_scan;

// The crates' modules by their old names, `crate::time` and so on (docs/rust-crates-plan.md).
use portalcast_base::{art_marker, clock_trust, kind, log, settings, time};
#[cfg(test)]
use portalcast_base::{db, schema, title_clean};
use portalcast_media::{jellyfin_relay, local_images, media_probe, subtitle_choices};
use portalcast_net::{api, list_source, tmdb_http, upstream};
use portalcast_titles::{
    enrich_run, enrich_sources, library_names, library_nfo, match_rules, title_people, title_store,
    tmdb_meta,
};
