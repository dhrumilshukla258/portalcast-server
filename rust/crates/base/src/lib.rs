//! What every part of the server stands on: no routes, no requests to others.

#[cfg(any(test, feature = "testing"))]
pub mod testing;

/// A line of the log, which `docker logs` shows.
pub fn log(event: serde_json::Value) {
    eprintln!("{event}");
}
