//! Which areas this program answers: the start-up values that give an area to it, and the server without Node
//! (`PORTALCAST_ALONE=1`, alone.rs).

/// Whether the server runs without Node.
pub fn is_on() -> bool {
    crate::env_file::is_alone()
}

/// Whether the start-up value `name` gives its area to this program.
pub fn is_rust(name: &str) -> bool {
    is_on() || std::env::var(name).is_ok_and(|value| value == "rust")
}
