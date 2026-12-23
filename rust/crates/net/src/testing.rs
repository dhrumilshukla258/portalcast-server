//! What the tests of several areas share: a stand-in for each kind of site. Only for tests: the feature `testing`.

pub mod relay;
pub mod sites;

pub use relay::{Setup, follow_events, lines_of, log_of, set_up, sha1, words};
use serde_json::Value;
use std::collections::HashMap;
use std::net::IpAddr;

/// rust/tests/cases/images.json, recorded by gen-images.ts.
pub fn recorded_images() -> Value {
    let file = portalcast_base::testing::cases().join("images.json");
    serde_json::from_str(&std::fs::read_to_string(file).unwrap()).unwrap()
}

/// The recording's names and their addresses.
pub fn names(all: &Value) -> HashMap<String, Vec<IpAddr>> {
    let names = all["names"].as_object().unwrap().iter();
    names
        .map(|(name, list)| {
            let list = list.as_array().unwrap().iter();
            let list = list.map(|a| a.as_str().unwrap().parse().unwrap());
            (name.clone(), list.collect())
        })
        .collect()
}
