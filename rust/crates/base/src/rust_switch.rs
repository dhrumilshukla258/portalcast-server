//! Which areas this program answers: the start-up values that give an area to it, and the server without Node
//! (`PORTALCAST_ALONE=1`, alone.rs).

use hyper::header::{self, HeaderMap};

/// Whether the server runs without Node.
pub fn is_on() -> bool {
    crate::env_file::is_alone()
}

/// Whether a request is Node's because it asks for a part (`Range`) of an answer that is made whole here: hapi cuts one
/// out of any. Without Node the whole is sent, for which every client that asks for a part is ready.
pub fn leaves_part(headers: &HeaderMap) -> bool {
    headers.contains_key(header::RANGE) && !is_on()
}

/// Whether the start-up value `name` gives its area to this program.
pub fn is_rust(name: &str) -> bool {
    is_on() || std::env::var(name).is_ok_and(|value| value == "rust")
}
