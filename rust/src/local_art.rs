//! My Library's pictures as addresses (src/content/library/art.ts, the parts that write one).
//!
//! A local picture is stored as a marker, `local-art:<id>:<kind>:<version>`, in content_meta
//! (`<id>`: a title's number, or `c<content id>` for a picture chosen in Admin) or made from an
//! episode's own thumbnail (`f<file id>`). It goes out as a signed address of this server:
//! `<origin>/api/images/local?a=<id>.<kind>.<version>&s=<signature>`, so nobody can walk the ids.
//! Every picture passes `catalog_page::proxied_image_url`, which asks here for a marker: cards,
//! details, people and watch progress get local pictures through it.

use crate::catalog_page::{ImageCtx, cached_tmdb_url, json_str, raw_str};
use crate::js_json::JsObject;

const PREFIX: &str = "local-art:";
/// art.ts withArtUrls: the fields of a list item that hold a picture.
const FIELDS: [&str; 5] = [
    "screenshot_uri",
    "cover",
    "backdrop_path",
    "backdrop_hd_path",
    "logo_path",
];

/// art.ts isArtMarker.
pub(crate) fn is_marker(url: &str) -> bool {
    url.starts_with(PREFIX)
}

/// art.ts artMarker.
pub(crate) fn marker(id: &str, kind: &str, version: i64) -> String {
    format!("{PREFIX}{id}:{kind}:{version}")
}

/// art.ts artUrl of a marker.
pub(crate) fn art_url(marker: &str, ctx: &ImageCtx) -> String {
    let mut parts = marker.strip_prefix(PREFIX).unwrap_or(marker).split(':');
    let id = parts.next().unwrap_or("");
    // A missing part is `undefined` in a JavaScript template.
    let kind = parts.next().unwrap_or("undefined");
    let version = parts.next().filter(|v| !v.is_empty()).unwrap_or("0");
    let a = format!("{id}.{kind}.{version}");
    let s = ctx.secret.local_art_signature(&a);
    format!("{}/api/images/local?a={a}&s={s}", ctx.origin)
}

/// art.ts withArtUrls: a local item's markers become addresses, its TMDB pictures the image
/// cache's; any other text stays.
pub(crate) fn with_art_urls(item: &mut JsObject, ctx: &ImageCtx) -> Option<()> {
    let text = |item: &JsObject, key: &str| -> Option<Option<String>> {
        match item.get(key).filter(|raw| raw.starts_with('"')) {
            Some(raw) => raw_str(raw).map(Some),
            None => Some(None),
        }
    };
    if let Some(logo) = text(item, "logo")?.filter(|l| is_marker(l)) {
        item.set("logo", Some(json_str(&art_url(&logo, ctx))));
    }
    for key in FIELDS {
        let Some(url) = text(item, key)? else {
            continue;
        };
        let out = if is_marker(&url) {
            art_url(&url, ctx)
        } else if url.is_ascii() {
            cached_tmdb_url(&url, ctx)
        } else {
            continue; // never a TMDB image's address
        };
        item.set(key, Some(json_str(&out)));
    }
    Some(())
}
