//! What the tests of several areas share, also those of other crates. Only for tests: the feature `testing`.

use serde_json::Value;

/// The recorded cases of the library's pure parts (rust/tests/cases/library-scan.json), by name.
pub fn recorded(part: &str) -> Vec<Value> {
    let file = portalcast_base::testing::cases().join("library-scan.json");
    let all: Value = serde_json::from_str(&std::fs::read_to_string(file).unwrap()).unwrap();
    let cases = all["pure"][part].as_array().unwrap().clone();
    assert!(!cases.is_empty(), "{part}");
    cases
}
