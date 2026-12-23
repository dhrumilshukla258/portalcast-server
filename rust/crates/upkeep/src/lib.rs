//! What keeps the server tidy: the nightly jobs and their queue, the catalog keeper and its triggers, the nightly clean-up, the storage steps, poster prefill.

pub mod catalog_keeper;
pub mod catalog_triggers;
pub mod cleanup;
pub mod jobs;
pub mod poster_prefill;
pub mod storage_steps;

// The crates' modules by their old names, `crate::time` and so on (docs/rust-crates-plan.md).
#[cfg(test)]
use portalcast_base::schema;
use portalcast_base::{
    backup, clock_trust, db, heavy_turn, integrity, local_time, log, settings, time,
};
#[cfg(test)]
use portalcast_catalog::override_store;
use portalcast_catalog::{answer_version, catalog_groups, catalog_route};
use portalcast_media::image_cache;
use portalcast_net::{api, list_store};
#[cfg(test)]
use portalcast_titles::catalog_build;
use portalcast_titles::people_jobs;
