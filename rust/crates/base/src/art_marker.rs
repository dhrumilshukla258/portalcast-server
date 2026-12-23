//! My Library's pictures as addresses, the part both the library and the catalog need: the marker
//! (src/content/library/art.ts artMarker). The rest of it (what the marker turns into) is local_art.rs.

pub const PREFIX: &str = "local-art:";

/// art.ts artMarker.
pub fn marker(id: &str, kind: &str, version: i64) -> String {
    format!("{PREFIX}{id}:{kind}:{version}")
}
