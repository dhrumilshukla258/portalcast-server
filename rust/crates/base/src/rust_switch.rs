//! Which areas this program answers: the start-up values that give an area to it, and the server without Node
//! (`PORTALCAST_ALONE=1`, alone.rs).

use std::sync::LazyLock;

/// Whether the server runs without Node.
pub fn is_on() -> bool {
    static IS_ON: LazyLock<bool> =
        LazyLock::new(|| std::env::var("PORTALCAST_ALONE").is_ok_and(|value| value == "1"));
    *IS_ON
}

/// Whether the start-up value `name` gives its area to this program.
pub fn is_rust(name: &str) -> bool {
    is_on() || std::env::var(name).is_ok_and(|value| value == "rust")
}
