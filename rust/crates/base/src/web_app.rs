//! The web app's page and files, answered here instead of by Node, with the answers Node's
//! src/infra/webApp.ts gives on hapi + inert (rust/tests/cases/web-app.json is made from it):
//!
//! - A path naming a file type the app ships (.js .css .png .jpg .jpeg .webp .gif .ico .svg
//!   .webmanifest) gets that file; any other path gets index.html (the app routes in the
//!   browser), with the page's Content-Security-Policy.
//! - Vite's hashed bundle files (`assets/name-<hash>.js|css`) are kept a year (immutable);
//!   everything else `no-cache`, revalidated by ETag (the content's SHA-1, as inert) or
//!   Last-Modified.
//! - gzip or deflate as hapi picks them from Accept-Encoding, for compressible types of 1 KiB
//!   and more; the compressed bytes are made once per file version and kept.
//!
//! Anything this does not answer exactly as Node would goes on to Node: other methods, paths
//! that need decoding or normalising, Node's own routes, ranges (without Node the whole file is
//! sent), missing files, dates it cannot read.

use crate::body::{self, Body};
use bytes::Bytes;
use http_body_util::{BodyExt, Full};
use hyper::header::{self, HeaderMap, HeaderValue};
use hyper::{Method, Response, StatusCode};
use regex::Regex;
use sha1::{Digest, Sha1};
use std::collections::HashMap;
use std::io::Write;
use std::path::{Component, Path, PathBuf};
use std::sync::{Arc, LazyLock, Mutex, OnceLock};
use std::time::SystemTime;

const CSP: &str = "default-src * 'unsafe-inline' data: blob:; object-src 'none'; base-uri 'self'; frame-ancestors 'self';";
/// hapi's `compression.minBytes`.
pub const MIN_COMPRESS: usize = 1024;
/// hapi's CORS answer with `additionalExposedHeaders: ["ETag"]`.
pub const EXPOSED: &str = "WWW-Authenticate,Server-Authorization,ETag";

static HASHED: LazyLock<Regex> = LazyLock::new(|| {
    Regex::new(r"^assets/[^/]+-[A-Za-z0-9_-]{8,}\.(js|css)$").expect("hashed-asset pattern")
});

/// Content type and whether hapi compresses it (mime-db via @hapi/mimos).
fn file_type(name: &str) -> Option<(&'static str, bool)> {
    let ext = name.rsplit_once('.')?.1;
    Some(match ext {
        "html" => ("text/html; charset=utf-8", true),
        "js" => ("text/javascript; charset=utf-8", true),
        "css" => ("text/css; charset=utf-8", true),
        "png" => ("image/png", false),
        "jpg" | "jpeg" => ("image/jpeg", false),
        "webp" => ("image/webp", false),
        "gif" => ("image/gif", false),
        "ico" => ("image/x-icon", true),
        "svg" => ("image/svg+xml", true),
        "webmanifest" => ("application/manifest+json", true),
        _ => return None,
    })
}

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum Encoding {
    Identity,
    Gzip,
    Deflate,
}

impl Encoding {
    pub fn name(self) -> &'static str {
        match self {
            Encoding::Identity => "identity",
            Encoding::Gzip => "gzip",
            Encoding::Deflate => "deflate",
        }
    }
}

/// @hapi/accept's encoding choice among hapi's `['identity', 'gzip', 'deflate']`. None when
/// hapi would pick nothing usable (everything refused), which is left to Node.
pub fn accept_encoding(header: Option<&str>) -> Option<Encoding> {
    const PREFS: [&str; 3] = ["identity", "gzip", "deflate"];
    let Some(raw) = header.filter(|h| !h.is_empty()) else {
        return Some(Encoding::Identity);
    };
    let normalized: String = raw.chars().filter(|c| *c != ' ' && *c != '\t').collect();
    struct Sel {
        token: String,
        pos: usize,
        q: f64,
        pref: Option<usize>,
    }
    let mut seen = Vec::new();
    let mut selections = Vec::new();
    for (pos, part) in normalized.split(',').enumerate() {
        if part.is_empty() {
            continue;
        }
        let params: Vec<&str> = part.split(';').collect();
        if params.len() > 2 {
            return Some(Encoding::Identity); // hapi: invalid header -> identity
        }
        let mut token = params[0].to_ascii_lowercase();
        if token.is_empty() {
            return Some(Encoding::Identity);
        }
        if token == "x-gzip" {
            token = "gzip".into();
        } else if token == "x-compress" {
            token = "compress".into();
        }
        let pref = PREFS.iter().position(|p| *p == token);
        seen.push(token.clone());
        let mut q = 1.0;
        if let Some(param) = params.get(1) {
            let mut kv = param.splitn(3, '=');
            let key = kv.next().unwrap_or("");
            let Some(value) = kv.next().filter(|v| !v.is_empty()) else {
                return Some(Encoding::Identity);
            };
            if key != "q" && key != "Q" {
                return Some(Encoding::Identity);
            }
            let score = js_parse_float(value);
            if score == Some(0.0) {
                continue;
            }
            if let Some(s) = score
                && s.is_finite()
                && (0.001..=1.0).contains(&s)
            {
                q = s;
            }
        }
        selections.push(Sel {
            token,
            pos,
            q,
            pref,
        });
    }
    selections.sort_by(|a, b| {
        use std::cmp::Ordering;
        if a.q != b.q {
            return b.q.partial_cmp(&a.q).unwrap_or(Ordering::Equal);
        }
        if a.pref != b.pref {
            return match (a.pref, b.pref) {
                (None, _) => Ordering::Greater,
                (_, None) => Ordering::Less,
                (Some(x), Some(y)) => x.cmp(&y),
            };
        }
        a.pos.cmp(&b.pos)
    });
    let mut values: Vec<String> = selections.into_iter().map(|s| s.token).collect();
    if !seen.iter().any(|t| t == "identity") {
        values.push("identity".into());
    }
    for value in values {
        let pick = if value == "*" {
            PREFS
                .iter()
                .find(|p| !seen.iter().any(|t| t == *p))
                .copied()
        } else {
            PREFS.iter().find(|p| **p == value).copied()
        };
        match pick {
            Some("identity") => return Some(Encoding::Identity),
            Some("gzip") => return Some(Encoding::Gzip),
            Some("deflate") => return Some(Encoding::Deflate),
            _ => {}
        }
    }
    None
}

/// JavaScript's `parseFloat` for q-values: the longest leading decimal number.
fn js_parse_float(s: &str) -> Option<f64> {
    let end = s
        .char_indices()
        .take_while(|(i, c)| {
            c.is_ascii_digit() || *c == '.' || (*i == 0 && (*c == '-' || *c == '+'))
        })
        .map(|(i, c)| i + c.len_utf8())
        .last()?;
    let mut text = &s[..end];
    // "1.2.3" parses as 1.2.
    if let Some(second) = text.match_indices('.').nth(1) {
        text = &text[..second.0];
    }
    text.parse().ok()
}

/// One version of one file, read whole (the app is a few MB) and compressed on first use.
struct Entry {
    len: u64,
    modified: SystemTime,
    bytes: Bytes,
    etag: String,
    last_modified: String,
    gzip: OnceLock<Bytes>,
    deflate: OnceLock<Bytes>,
}

impl Entry {
    fn encoded(&self, encoding: Encoding) -> Bytes {
        match encoding {
            Encoding::Identity => self.bytes.clone(),
            Encoding::Gzip => self
                .gzip
                .get_or_init(|| compress(&self.bytes, encoding))
                .clone(),
            Encoding::Deflate => self
                .deflate
                .get_or_init(|| compress(&self.bytes, encoding))
                .clone(),
        }
    }
}

/// The bytes as hapi sends them for this encoding (zlib's default level, as Node's).
pub fn compress(bytes: &[u8], encoding: Encoding) -> Bytes {
    let out = match encoding {
        Encoding::Identity => return Bytes::copy_from_slice(bytes),
        Encoding::Gzip => {
            let mut e = flate2::write::GzEncoder::new(Vec::new(), flate2::Compression::default());
            let _ = e.write_all(bytes);
            e.finish()
        }
        Encoding::Deflate => {
            let mut e = flate2::write::ZlibEncoder::new(Vec::new(), flate2::Compression::default());
            let _ = e.write_all(bytes);
            e.finish()
        }
    };
    Bytes::from(out.unwrap_or_default())
}

pub struct WebApp {
    root: PathBuf,
    files: Mutex<HashMap<PathBuf, Arc<Entry>>>,
}

/// What the request asked, as far as the web app cares.
pub struct Asked<'a> {
    pub method: &'a Method,
    /// The request target's path, as sent (not decoded).
    pub path: &'a str,
    pub headers: &'a HeaderMap,
    /// Strict-Transport-Security is sent (src/infra/clientIp.ts isSecureRequest).
    pub secure: bool,
}

/// Paths Node answers with its own routes (or that need its decoding) go to Node.
fn ours(path: &str) -> bool {
    let Some(rest) = path.strip_prefix('/') else {
        return false;
    };
    let plain = rest
        .bytes()
        .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'.' | b'_' | b'~' | b'/' | b'-'));
    if !plain || rest.contains("//") || rest.split('/').any(|seg| seg.starts_with('.')) {
        return false;
    }
    // hapi's router and the auth check compare paths case-sensitively, so this does too.
    !(rest.starts_with("api")
        || rest.starts_with("socket.io")
        || rest.starts_with("uploads")
        || rest.starts_with("player/")
        || rest.starts_with("live.m3u8")
        || rest.starts_with("portal/proxy")
        || rest == "contentmanager")
}

fn header_str(headers: &HeaderMap, name: header::HeaderName) -> Option<&str> {
    headers.get(name).and_then(|v| v.to_str().ok())
}

/// hapi's Response.unmodified: true (304), a weak tag to answer with (304), or false.
enum Unmodified {
    No,
    Yes,
    Weak(String),
}

fn unmodified(headers: &HeaderMap, etag: &str, last_modified: &str) -> Option<Unmodified> {
    if let Some(inm) = headers.get(header::IF_NONE_MATCH) {
        let inm = inm.to_str().ok()?;
        let base = &etag[..etag.len() - 1];
        for tag in split_comma(inm) {
            if tag == etag {
                return Some(Unmodified::Yes);
            }
            if tag.strip_prefix("W/") == Some(etag) {
                return Some(Unmodified::Weak(tag.to_string()));
            }
            for encoder in ["identity", "gzip", "deflate"] {
                if tag.len() == base.len() + encoder.len() + 2
                    && tag.starts_with(base)
                    && tag[base.len()..] == format!("-{encoder}\"")
                {
                    return Some(Unmodified::Yes);
                }
            }
        }
        return Some(Unmodified::No);
    }
    let Some(ims) = headers.get(header::IF_MODIFIED_SINCE) else {
        return Some(Unmodified::No);
    };
    let ims = ims.to_str().ok()?;
    // JavaScript's Date.parse reads many forms; only HTTP dates are read here, the rest is
    // left to Node. ("garbage" is not a date to either.)
    let since = match httpdate::parse_http_date(ims) {
        Ok(t) => t,
        Err(_) if ims.chars().all(|c| c.is_ascii_alphabetic()) => return Some(Unmodified::No),
        Err(_) => return None,
    };
    let modified = httpdate::parse_http_date(last_modified).ok()?;
    Some(if since >= modified {
        Unmodified::Yes
    } else {
        Unmodified::No
    })
}

/// `"a", "b"` split as hapi splits If-None-Match (`/\s*,\s*/`).
fn split_comma(s: &str) -> impl Iterator<Item = &str> {
    let last = s.split(',').count() - 1;
    s.split(',').enumerate().map(move |(i, part)| {
        let part = if i > 0 { part.trim_start() } else { part };
        if i < last { part.trim_end() } else { part }
    })
}

/// The systems whose disks take `a.js` and `A.js` for one file.
const FOLDS_CASE: bool = cfg!(any(windows, target_os = "macos"));

/// What a file is held under. Where the disk folds case every spelling is one entry: else each one a caller
/// makes up would keep a copy of its own.
fn cache_key(path: &Path, folds_case: bool) -> PathBuf {
    match path.to_str() {
        Some(text) if folds_case => PathBuf::from(text.to_ascii_lowercase()),
        _ => path.to_path_buf(),
    }
}

impl WebApp {
    /// The web app in `PORTALCAST_PUBLIC`, else `public/` in the working folder, as Node.
    #[expect(clippy::new_without_default, reason = "it reads the environment")]
    pub fn new() -> Self {
        let root = std::env::var_os("PORTALCAST_PUBLIC")
            .map(PathBuf::from)
            .unwrap_or_else(|| PathBuf::from("public"));
        WebApp::at(root)
    }

    pub fn at(root: PathBuf) -> Self {
        WebApp {
            root,
            files: Mutex::new(HashMap::new()),
        }
    }

    /// The file's current version: read again when its size or time changed (a new build).
    fn entry(&self, path: &Path) -> Option<Arc<Entry>> {
        let key = cache_key(path, FOLDS_CASE);
        let Some(meta) = std::fs::metadata(path).ok().filter(|m| m.is_file()) else {
            // Gone (a new build): forget the old version.
            self.files
                .lock()
                .unwrap_or_else(|e| e.into_inner())
                .remove(&key);
            return None;
        };
        let modified = meta.modified().ok()?;
        {
            let files = self.files.lock().unwrap_or_else(|e| e.into_inner());
            if let Some(entry) = files.get(&key)
                && entry.len == meta.len()
                && entry.modified == modified
            {
                return Some(entry.clone());
            }
        }
        let bytes = std::fs::read(path).ok()?;
        if bytes.len() as u64 != meta.len() {
            return None; // written while read: Node answers this one
        }
        let hash = Sha1::digest(&bytes);
        let etag = format!(
            "\"{}\"",
            hash.iter().map(|b| format!("{b:02x}")).collect::<String>()
        );
        let entry = Arc::new(Entry {
            len: meta.len(),
            modified,
            last_modified: httpdate::fmt_http_date(modified),
            etag,
            bytes: Bytes::from(bytes),
            gzip: OnceLock::new(),
            deflate: OnceLock::new(),
        });
        let mut files = self.files.lock().unwrap_or_else(|e| e.into_inner());
        if files.insert(key, entry.clone()).is_some() {
            // A new build: what the old one had and this one has not is never asked for again.
            files.retain(|path, _| path.is_file());
        }
        Some(entry)
    }

    /// The file of this name in the web app's folder. None: the name leads elsewhere ("/x" of the address "//x" is a
    /// path from the root of the disk, and joining it would drop the folder).
    fn inside(&self, name: &str) -> Option<PathBuf> {
        let mut parts = Path::new(name).components();
        (!name.is_empty() && parts.all(|part| matches!(part, Component::Normal(_))))
            .then(|| self.root.join(name))
    }

    /// The answer, or None when Node must answer.
    pub fn serve(&self, asked: &Asked) -> Option<Response<Body>> {
        let head = match *asked.method {
            Method::GET => false,
            Method::HEAD => true,
            _ => return None,
        };
        if !ours(asked.path) || crate::rust_switch::leaves_part(asked.headers) {
            return None;
        }
        let param = &asked.path[1..];
        let asset = file_type(param).filter(|_| !param.ends_with(".html"));
        let (file, (content_type, compressible), page) = match asset.zip(self.inside(param)) {
            Some((kind, file)) => (file, kind, false),
            None => (
                self.root.join("index.html"),
                ("text/html; charset=utf-8", true),
                true,
            ),
        };
        let entry = self.entry(&file)?;
        let encoding = accept_encoding(header_str(asked.headers, header::ACCEPT_ENCODING))?;

        let mut status = StatusCode::OK;
        let mut etag = entry.etag.clone();
        match unmodified(asked.headers, &entry.etag, &entry.last_modified)? {
            Unmodified::No => {}
            Unmodified::Yes => status = StatusCode::NOT_MODIFIED,
            Unmodified::Weak(tag) => {
                status = StatusCode::NOT_MODIFIED;
                etag = tag;
            }
        }
        // hapi: a 304 has no length, so the size threshold does not apply to it.
        let negotiates = compressible
            && (status == StatusCode::NOT_MODIFIED || entry.bytes.len() >= MIN_COMPRESS);
        let encoding = if negotiates {
            encoding
        } else {
            Encoding::Identity
        };
        if encoding != Encoding::Identity {
            etag = format!("{}-{}\"", &etag[..etag.len() - 1], encoding.name());
        }
        let sends_body = !head && status == StatusCode::OK;

        let hashed = HASHED.is_match(param);
        let mut response = Response::new(body::empty());
        *response.status_mut() = status;
        let h = response.headers_mut();
        let mut set = |name: &'static str, value: &str| {
            if let Ok(v) = HeaderValue::from_str(value) {
                h.insert(name, v);
            }
        };
        set(
            "cache-control",
            if hashed {
                "public, max-age=31536000, immutable"
            } else {
                "no-cache"
            },
        );
        set("content-type", content_type);
        set("last-modified", &entry.last_modified);
        set("etag", &etag);
        set(
            "vary",
            if negotiates {
                "origin,accept-encoding"
            } else {
                "origin"
            },
        );
        if let Some(origin) = header_str(asked.headers, header::ORIGIN) {
            set("access-control-allow-origin", origin);
        }
        set("access-control-expose-headers", EXPOSED);
        // inert adds it while preparing the file, which a HEAD still does and a GET 304 skips.
        if status == StatusCode::OK || head {
            set("accept-ranges", "bytes");
        }
        if page {
            set("content-security-policy", CSP);
            set("x-frame-options", "SAMEORIGIN");
        }
        set("x-content-type-options", "nosniff");
        set("referrer-policy", "strict-origin-when-cross-origin");
        set(
            "permissions-policy",
            "camera=(), microphone=(), geolocation=(), payment=()",
        );
        if asked.secure {
            set(
                "strict-transport-security",
                "max-age=15552000; includeSubDomains",
            );
        }
        if sends_body {
            let bytes = entry.encoded(encoding);
            if encoding != Encoding::Identity {
                set("content-encoding", encoding.name());
            }
            set("content-length", &bytes.len().to_string());
            *response.body_mut() = Full::new(bytes)
                .map_err(|never| match never {})
                .boxed_unsync();
        } else if head && status == StatusCode::OK {
            set("content-length", &entry.bytes.len().to_string());
        }
        Some(response)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_disk_that_folds_case_holds_a_file_once() {
        let (a, b) = (
            Path::new("public/assets/App.js"),
            Path::new("public/ASSETS/app.JS"),
        );
        assert_eq!(cache_key(a, true), cache_key(b, true));
        assert_ne!(cache_key(a, false), cache_key(b, false));
    }

    #[test]
    fn a_new_build_forgets_the_files_of_the_old_one() {
        let folder = crate::testing::TempFolder::new("new-build");
        let (page, old) = (folder.0.join("index.html"), folder.0.join("app-1.js"));
        std::fs::write(&page, "one").unwrap();
        std::fs::write(&old, "1").unwrap();
        let app = WebApp::at(folder.0.clone());
        assert!(app.entry(&page).is_some() && app.entry(&old).is_some());
        std::fs::remove_file(&old).unwrap();
        std::fs::write(&page, "the second").unwrap();
        assert!(app.entry(&page).is_some());
        assert_eq!(app.files.lock().unwrap().len(), 1);
    }

    #[test]
    fn encodings_are_picked_as_hapi_picks_them() {
        let pick = |h: &str| accept_encoding(Some(h));
        assert_eq!(accept_encoding(None), Some(Encoding::Identity));
        assert_eq!(pick("gzip, deflate, br"), Some(Encoding::Gzip));
        assert_eq!(pick("br"), Some(Encoding::Identity));
        assert_eq!(pick("deflate;q=0.5, gzip;q=0.5"), Some(Encoding::Gzip));
        assert_eq!(pick("gzip;q=0, deflate;q=0.5"), Some(Encoding::Deflate));
        assert_eq!(pick("identity;q=1, gzip;q=0.9"), Some(Encoding::Identity));
        assert_eq!(pick("*"), Some(Encoding::Identity));
        assert_eq!(pick("x-gzip"), Some(Encoding::Gzip));
        assert_eq!(pick("gzip;q=1;x=2"), Some(Encoding::Identity));
        assert_eq!(pick("identity;q=0"), None);
    }

    /// Every case in rust/tests/cases/web-app.json (Node's own answers, gen-web-app.ts).
    #[test]
    fn answers_match_node() {
        use std::io::Read;
        let dir = crate::testing::cases();
        let cases: serde_json::Value =
            serde_json::from_str(&std::fs::read_to_string(dir.join("web-app.json")).unwrap())
                .unwrap();
        let app = WebApp::at(dir.join("public"));
        let runtime = tokio::runtime::Builder::new_current_thread()
            .build()
            .unwrap();
        for case in cases.as_array().unwrap() {
            let method: Method = case["method"].as_str().unwrap().parse().unwrap();
            let url = case["url"].as_str().unwrap();
            let mut headers = HeaderMap::new();
            for (k, v) in case["headers"].as_object().unwrap() {
                headers.insert(
                    header::HeaderName::from_bytes(k.as_bytes()).unwrap(),
                    HeaderValue::from_str(v.as_str().unwrap()).unwrap(),
                );
            }
            let label = format!("{method} {url} {}", case["headers"]);
            let response = app
                .serve(&Asked {
                    method: &method,
                    path: url,
                    headers: &headers,
                    secure: false,
                })
                .unwrap_or_else(|| panic!("left to Node: {label}"));
            assert_eq!(
                response.status().as_u16(),
                case["status"].as_u64().unwrap() as u16,
                "{label}"
            );
            let (parts, body) = response.into_parts();
            let mut got: std::collections::BTreeMap<String, String> = parts
                .headers
                .iter()
                .map(|(k, v)| (k.to_string(), v.to_str().unwrap().to_string()))
                .collect();
            let length = got.remove("content-length");
            let mut want: std::collections::BTreeMap<String, String> = case["answer"]
                .as_object()
                .unwrap()
                .iter()
                .map(|(k, v)| (k.clone(), v.as_str().unwrap().to_string()))
                .collect();
            // The page itself when Node sent HTML (the SPA fallback), else the file asked for
            // (file names are matched exactly: Linux's case, not Windows').
            let html = want
                .get("content-type")
                .is_some_and(|t| t.starts_with("text/html"));
            if let Some(m) = want.get_mut("last-modified") {
                let file = if !html && url.contains('.') {
                    dir.join("public").join(&url[1..])
                } else {
                    dir.join("public/index.html")
                };
                *m = httpdate::fmt_http_date(std::fs::metadata(file).unwrap().modified().unwrap());
            }
            assert_eq!(got, want, "{label}");
            let raw = runtime.block_on(body.collect()).unwrap().to_bytes();
            if let Some(length) = length
                && method == Method::GET
            {
                assert_eq!(length.parse::<usize>().unwrap(), raw.len(), "{label}");
            }
            let mut decoded = Vec::new();
            match got.get("content-encoding").map(String::as_str) {
                Some("gzip") => flate2::read::GzDecoder::new(&raw[..])
                    .read_to_end(&mut decoded)
                    .unwrap(),
                Some("deflate") => flate2::read::ZlibDecoder::new(&raw[..])
                    .read_to_end(&mut decoded)
                    .unwrap(),
                _ => {
                    decoded = raw.to_vec();
                    0
                }
            };
            assert_eq!(
                decoded.len() as u64,
                case["bodyLength"].as_u64().unwrap(),
                "{label}"
            );
            let sha: String = Sha1::digest(&decoded)
                .iter()
                .map(|b| format!("{b:02x}"))
                .collect();
            assert_eq!(sha, case["bodySha1"].as_str().unwrap(), "{label}");
        }
    }

    #[test]
    fn only_files_of_the_web_app_are_named() {
        let app = WebApp::at(PathBuf::from("public"));
        let file = app.inside("assets/plain.js");
        assert_eq!(file, Some(Path::new("public").join("assets/plain.js")));
        for name in [
            "",
            "/app/plain.js",
            "/plain.js",
            "../plain.js",
            "a/../../plain.js",
        ] {
            assert_eq!(app.inside(name), None, "{name}");
        }
    }

    #[test]
    fn node_routes_and_odd_paths_stay_with_node() {
        for path in [
            "/",
            "/movies/123",
            "/assets/index-AbCdEf12.js",
            "/deep/dir/",
            "/v2/x",
        ] {
            assert!(ours(path), "{path}");
        }
        for path in [
            "/api/v2/movies",
            "/api",
            "/socket.io/",
            "/uploads/a.png",
            "/player/1",
            "/live.m3u8",
            "/portal/proxy",
            "/contentmanager",
            "/a/../b",
            "/.well-known/x",
            "/a//b",
            "/caf%C3%A9",
            "/a b",
            "relative",
        ] {
            assert!(!ours(path), "{path}");
        }
    }
}
