//! The images apps load through this server: GET /api/images/tmdb/{size}/{file},
//! /api/images/proxy?u=&s= (any address this server signed) and /api/images/{path} (the active
//! portal's own), as routes/library/stream.ts and routes/stalkerV2/playlist.ts answer them on
//! hapi. rust/tests/cases/images.json is recorded from those routes.
//!
//! What must stay true (infra/imageFetch.ts):
//! - Every hop of a fetch is the provider's own host (for `proxy`: an image file on the provider
//!   itself), or has a public address, checked and then connected to (upstream.rs).
//! - An image that is refused, missing or no image is a plain 404 kept a short while by the apps, and
//!   no security event: its address came from the provider's lists. Only a wrong signature is one.
//! - At most 8 MB of an image is read (25 MB from TMDB), and what is sent is named by its bytes, not
//!   by what the other side says. An SVG goes out with a policy that makes it inert.
//!
//! Memory while fetching: 24 bodies at once, each up to 1 MB, and beside them 4 larger ones. Kept and
//! sent images: image_cache.rs.
//!
//! When every place stays taken (slow hosts), or an image has no room in memory and no file, Node
//! gets the request (`busy`, `memory`), always before anything of an answer is sent. That cannot go
//! round in a circle: Node fetches from the address itself, never through here. And it is bounded:
//! this side's own request is closed first, Node makes one download per address however many ask,
//! and it is given at most 16 addresses a minute per host and 64 in all (`Overflow`). Past that the
//! answer is a 404 kept 5 seconds, or for TMDB the redirect.
//!
//! No image has an ETag, so nothing here is ever a 304; hapi cuts a Range out of a 200 itself.
//!
//! Left to Node: /api/images/local, HEAD, a path or query hapi would refuse or read differently, a
//! suffix range longer than the image (hapi's answer is malformed), an address the URL parser
//! refuses, a body in an encoding not asked for, a host whose TLS or HTTP this cannot speak, and
//! installs with an outbound proxy (upstream.rs).

use crate::api::{self, Stamp};
use crate::body::{self, Body};
use crate::image_cache::{Fetched, Found, ImageCache, Key, OnDisk, folder};
use crate::secret::Secret;
use crate::sniff_image::{ImageKind, SVG_POLICY, sniff};
use crate::upstream::{Ask, Facts, Failed, Got, Limits, Reach, Resolver, Upstream};
use crate::web_app::{EXPOSED, Encoding, MIN_COMPRESS, accept_encoding, compress};
use bytes::Bytes;
use http_body_util::{BodyExt, Full};
use hyper::header::{self, HeaderMap, HeaderName, HeaderValue};
use hyper::{Method, Response, StatusCode};
use regex::Regex;
use serde_json::{Value, json};
use std::collections::HashMap;
use std::io::Read;
use std::path::Path;
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, LazyLock, Mutex, PoisonError};
use std::time::{Duration, Instant};
use tokio::sync::{OwnedSemaphorePermit, Semaphore};
use url::Url;

const MB: usize = 1024 * 1024;
/// imageFetch.ts MAX_IMAGE_BYTES, and imageCache.ts maxContentLength.
const MAX_IMAGE: usize = 8 * MB;
const MAX_TMDB: usize = 25 * MB;
/// Bodies read at once, and what one may hold without a place for a large one.
const BODIES: usize = 24;
const SMALL_BODY: usize = MB;
const LARGE_BODIES: usize = 4;
/// The wait for one of those places.
const PLACE_WAIT: Duration = Duration::from_secs(4);
/// Addresses given to Node because this side is full, in OVERFLOW_FOR: per host, and in all.
const OVERFLOW_HOST: usize = 16;
const OVERFLOW_ALL: usize = 64;
const OVERFLOW_FOR: Duration = Duration::from_secs(60);
/// A whole fetch, with the wait for its turn and redirects (Node: 15 s for TMDB's request, none for
/// the others).
const FETCH_LIMIT: Duration = Duration::from_secs(30);

const IMAGE_CACHE: &str = "public, max-age=2592000";
const TMDB_CACHE: &str = "public, max-age=31536000, immutable";
/// playlist.ts MISSING_S and UNREACHABLE_S.
const MISSING: &str = "public, max-age=300";
const UNREACHABLE: &str = "public, max-age=60";
/// Neither side had room for it: asked again soon.
const BUSY: &str = "public, max-age=5";
const NO_CACHE: &str = "no-cache";

const SIZES: [&str; 11] = [
    "w45", "w92", "w154", "w185", "w300", "w342", "w500", "w780", "w1280", "h632", "original",
];

static TMDB_FILE: LazyLock<Regex> = LazyLock::new(|| {
    Regex::new(r"^[A-Za-z0-9_-]{4,80}\.(jpg|jpeg|png|svg|webp)$").expect("TMDB file name")
});
/// @hapi/ammo's headerRx: its `\s` in what a header can hold.
static RANGES: LazyLock<Regex> = LazyLock::new(|| {
    Regex::new(r"(?i-u)^bytes=[\t ,]*((?:[0-9]+-[0-9]*|-[0-9]+)(?:[\t ]*,[\t ]*(?:[0-9]+-[0-9]*|-[0-9]+))*)$")
        .expect("range header")
});

/// The ports fetch never connects to (the Fetch standard's "bad ports").
const NEVER_PORTS: [u16; 82] = [
    1, 7, 9, 11, 13, 15, 17, 19, 20, 21, 22, 23, 25, 37, 42, 43, 53, 69, 77, 79, 87, 95, 101, 102,
    103, 104, 109, 110, 111, 113, 115, 117, 119, 123, 135, 137, 139, 143, 161, 179, 389, 427, 465,
    512, 513, 514, 515, 526, 530, 531, 532, 540, 548, 554, 556, 563, 587, 601, 636, 989, 990, 993,
    995, 1719, 1720, 1723, 2049, 3659, 4045, 4190, 5060, 5061, 6000, 6566, 6665, 6666, 6667, 6668,
    6669, 6679, 6697, 10080,
];

/// storedSize: one copy per image, whatever size is asked.
fn stored_size(size: &str) -> &'static str {
    match size {
        "w780" | "w1280" | "original" => "w1280",
        _ => "w500",
    }
}

/// imageFetch.ts isImageName.
fn is_image_name(path: &str) -> bool {
    path.rsplit_once('.').is_some_and(|(_, ext)| {
        ["png", "jpg", "jpeg", "webp", "gif", "svg", "bmp", "ico"]
            .iter()
            .any(|e| ext.eq_ignore_ascii_case(e))
    })
}

/// imageFetch.ts isProviderImage: an image file on the active provider itself.
fn is_provider_image(url: &Url, facts: &Facts) -> bool {
    let same_port = facts
        .provider
        .as_ref()
        .is_some_and(|p| url.port_or_known_default() == Some(p.port));
    same_port
        && facts.is_provider_host(url.host_str().unwrap_or(""))
        && url.query().is_none_or(str::is_empty)
        && is_image_name(url.path())
}

/// Which image a request asks for.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Asked {
    Tmdb {
        size: String,
        file: String,
    },
    /// The path on the portal, decoded.
    Portal {
        path: String,
    },
    Proxy {
        u: Option<String>,
        s: Option<String>,
    },
}

impl Asked {
    /// `path` and `query` as they were sent (hapi routes on those). None: another route, or a form
    /// left to Node.
    pub fn read(method: &Method, path: &str, query: Option<&str>) -> Option<Asked> {
        if *method != Method::GET {
            return None;
        }
        let rest = path.strip_prefix("/api/images/")?;
        if rest.is_empty() || !rest.is_ascii() || rest == "local" {
            return None;
        }
        if rest == "proxy" {
            let (mut u, mut s) = (None, None);
            for (key, value) in url::form_urlencoded::parse(query.unwrap_or("").as_bytes()) {
                let slot = match &*key {
                    "u" => &mut u,
                    "s" => &mut s,
                    _ => continue,
                };
                // Twice: hapi makes a list of them.
                if slot.replace(value.into_owned()).is_some() {
                    return None;
                }
            }
            return Some(Asked::Proxy { u, s });
        }
        if let Some((size, file)) = rest
            .strip_prefix("tmdb/")
            .and_then(|r| r.split_once('/'))
            .filter(|(size, file)| !size.is_empty() && !file.is_empty() && !file.contains('/'))
        {
            return (!rest.contains('%')).then(|| Asked::Tmdb {
                size: size.to_string(),
                file: file.to_string(),
            });
        }
        // `+` is itself in a path.
        let plain = |text: &str| portalcast_base::query::decoded(&text.replace('+', "%2B"));
        let decoded = plain(rest)?;
        // hapi resolves dot segments, and decodes a fixed segment before it compares it.
        if decoded.split('/').any(|part| matches!(part, "." | "..")) {
            return None;
        }
        let first = rest.split('/').next().unwrap_or("");
        if first.contains('%') && matches!(plain(first)?.as_str(), "tmdb" | "proxy" | "local") {
            return None;
        }
        Some(Asked::Portal { path: decoded })
    }
}

/// What an answer is made with.
pub struct Ctx<'a> {
    pub request: api::Asked<'a>,
    /// The stamp as this caller's answers carry it (`Stamp::for_viewer`).
    pub stamp: Option<&'a Stamp>,
    /// The stamp's `upstream`.
    pub facts: Arc<Facts>,
    pub secret: &'a Secret,
    /// Setting `imageCacheGb` above 0.
    pub cache_on: bool,
    /// Setting `imageCacheFolder`.
    pub folder: &'a str,
    pub database: &'a Path,
}

pub struct Answered {
    pub response: Response<Body>,
    /// The security event to record: its kind and detail.
    pub event: Option<(&'static str, &'static str)>,
}

impl From<Response<Body>> for Answered {
    fn from(response: Response<Body>) -> Self {
        Answered {
            response,
            event: None,
        }
    }
}

/// Requests made since Node was last told, by the names outboundTraffic.ts counts them under.
#[derive(Default)]
struct Outbound {
    tmdb: AtomicU64,
    portal: AtomicU64,
    proxy: AtomicU64,
    /// When the portal last answered (0: not since).
    portal_answered: AtomicU64,
}

pub struct Images {
    cache: Arc<ImageCache>,
    /// For the provider's images and those of others, which Node asks for by fetch.
    upstream: Arc<Upstream>,
    /// For TMDB's, by axios: another client only where the two reach others differently.
    tmdb: Arc<Upstream>,
    bodies: Arc<Semaphore>,
    large: Arc<Semaphore>,
    place_wait: Duration,
    outbound: Outbound,
    overflow: Overflow,
    /// This process's environment lets Node connect as this does.
    direct: bool,
}

/// Where an image comes from, and the rules that go with it.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Source {
    Tmdb,
    Portal,
    Proxy,
}

impl Source {
    fn hops(self) -> usize {
        match self {
            Source::Portal => 3,
            Source::Tmdb | Source::Proxy => 5,
        }
    }

    fn most(self) -> usize {
        match self {
            Source::Tmdb => MAX_TMDB,
            Source::Portal | Source::Proxy => MAX_IMAGE,
        }
    }

    fn reach(self, url: &Url, hop: usize, facts: &Facts) -> Reach {
        let is_provider = match self {
            Source::Tmdb if hop == 0 => return Reach::Trusted,
            Source::Tmdb => false,
            Source::Portal => facts.is_provider_host(url.host_str().unwrap_or("")),
            Source::Proxy => is_provider_image(url, facts),
        };
        if is_provider {
            // The relays' rule for the provider's own name; the setting is about other hosts.
            Reach::Relay {
                home_network: false,
            }
        } else {
            Reach::Public
        }
    }
}

/// A body read whole, with the places it holds until its bytes are counted.
type Whole = (Vec<u8>, Vec<OwnedSemaphorePermit>);

/// Why there is no image to give.
enum NoImage {
    Failed(Failed),
    /// Left to Node.
    Node(&'static str),
}

impl From<Failed> for NoImage {
    fn from(failed: Failed) -> Self {
        NoImage::Failed(failed)
    }
}

impl Images {
    /// `limit`: the most bytes of images held at once, kept or being sent (Node: 64 MB kept).
    pub fn new(resolver: Arc<Resolver>, limit: usize) -> Arc<Self> {
        let tmdb = Upstream::new(resolver.clone(), Limits::IMAGES);
        let upstream = if crate::outbound_way::Ways::here().is_any() {
            Upstream::fetching(resolver, Limits::IMAGES)
        } else {
            tmdb.clone()
        };
        let direct = crate::upstream::environment_is_direct();
        Self::with(upstream, tmdb, limit, direct)
    }

    /// Its connections, for a stream that nobody else's client is there for.
    pub fn upstream(&self) -> Arc<Upstream> {
        self.tmdb.clone()
    }

    fn with(upstream: Arc<Upstream>, tmdb: Arc<Upstream>, limit: usize, direct: bool) -> Arc<Self> {
        Arc::new(Images {
            cache: ImageCache::new(limit),
            upstream,
            tmdb,
            bodies: Arc::new(Semaphore::new(BODIES)),
            large: Arc::new(Semaphore::new(LARGE_BODIES)),
            place_wait: PLACE_WAIT,
            outbound: Outbound::default(),
            overflow: Overflow::default(),
            direct,
        })
    }

    /// `{counts: {<kind>: n}, portalAnsweredAt: ms | null}` since the last call, for Node's
    /// countOutbound and noteOutboundResult; None when nothing was asked.
    pub fn outbound(&self) -> Option<Value> {
        let out = &self.outbound;
        let mut counts = serde_json::Map::new();
        for (kind, count) in [
            ("tmdb image", &out.tmdb),
            ("portal image", &out.portal),
            ("image proxy", &out.proxy),
        ] {
            let count = count.swap(0, Ordering::Relaxed);
            if count > 0 {
                counts.insert(kind.into(), count.into());
            }
        }
        let answered = out.portal_answered.swap(0, Ordering::Relaxed);
        if counts.is_empty() && answered == 0 {
            return None;
        }
        Some(json!({
            "counts": counts,
            "portalAnsweredAt": (answered > 0).then_some(answered),
        }))
    }

    /// The answer, or why it is left to Node (left_to_node.rs).
    pub async fn answer(
        self: &Arc<Self>,
        asked: &Asked,
        ctx: &Ctx<'_>,
    ) -> Result<Answered, &'static str> {
        if !self.direct || !ctx.facts.direct {
            return Err("proxy");
        }
        readable(ctx.request.headers).ok_or("headers")?;
        let answered = match asked {
            Asked::Tmdb { size, file } => self.tmdb(size, file, ctx).await,
            Asked::Portal { path } => self.portal(path, ctx).await,
            Asked::Proxy { u, s } => self.proxy(u.as_deref(), s.as_deref(), ctx).await,
        };
        match answered {
            Err("busy" | "memory") if !self.overflow.admits(asked) => {
                let response = match asked {
                    Asked::Tmdb { size, file } => at_tmdb(ctx, size, file),
                    _ => no_image(ctx, BUSY),
                };
                Ok(response.into())
            }
            answered => answered,
        }
    }

    /// A card's poster (w500) for the nightly pre-fill, not kept in memory: its caller saves it. None: there
    /// is no such image, or TMDB does not answer. Err: why Node has to fetch it.
    pub async fn poster(&self, file: &str, facts: &Facts) -> Result<Option<Vec<u8>>, &'static str> {
        if !self.direct || !facts.direct {
            return Err("proxy");
        }
        if !TMDB_FILE.is_match(file) {
            return Ok(None);
        }
        let address = format!("https://image.tmdb.org/t/p/w500/{file}");
        match self.fetch(&address, Source::Tmdb, facts).await {
            Fetched::Image(bytes, _) => Ok(Some(bytes)),
            Fetched::Missing | Fetched::Unreachable | Fetched::Passing(_) => Ok(None),
            Fetched::Node(why) => Err(why),
        }
    }

    async fn tmdb(
        self: &Arc<Self>,
        size: &str,
        file: &str,
        ctx: &Ctx<'_>,
    ) -> Result<Answered, &'static str> {
        if !SIZES.contains(&size) || !TMDB_FILE.is_match(file) {
            return Ok(plain(ctx, StatusCode::NOT_FOUND, "Not found").into());
        }
        let stored = stored_size(size);
        let key = Key::tmdb(&folder(ctx.folder, ctx.database), stored, file);
        let address = format!("https://image.tmdb.org/t/p/{stored}/{file}");
        let image = match self.image(key, address, Source::Tmdb, ctx).await {
            Found::Bytes(bytes) => Image::Bytes(bytes),
            Found::File(file) => Image::File(file),
            Found::Node(why) => return Err(why),
            Found::Missing | Found::Unreachable => return Ok(at_tmdb(ctx, size, file).into()),
        };
        let kind = match file.rsplit_once('.').map(|(_, ext)| ext) {
            Some("jpg" | "jpeg") => ImageKind::Jpg,
            Some("png") => ImageKind::Png,
            Some("webp") => ImageKind::Webp,
            _ => ImageKind::Svg,
        };
        Ok(self.send(ctx, image, kind, TMDB_CACHE).await?.into())
    }

    async fn portal(self: &Arc<Self>, path: &str, ctx: &Ctx<'_>) -> Result<Answered, &'static str> {
        if path.contains("..") || path.contains('?') || path.contains('#') {
            return Ok(refusal(ctx, StatusCode::BAD_REQUEST, "Invalid path").into());
        }
        if !is_image_name(path) {
            return Ok(refusal(ctx, StatusCode::BAD_REQUEST, "Not an image").into());
        }
        let address = format!("{}/{path}", ctx.facts.base);
        self.relayed(address, Source::Portal, ctx).await
    }

    async fn proxy(
        self: &Arc<Self>,
        u: Option<&str>,
        s: Option<&str>,
        ctx: &Ctx<'_>,
    ) -> Result<Answered, &'static str> {
        let Some(u) = u.filter(|u| !u.is_empty()) else {
            return Ok(refusal(ctx, StatusCode::BAD_REQUEST, "Missing u").into());
        };
        let signed = ctx.secret.image_proxy_signature(u);
        if !s.is_some_and(|s| same(s.as_bytes(), signed.as_bytes())) {
            return Ok(Answered {
                response: refusal(ctx, StatusCode::FORBIDDEN, "Forbidden"),
                event: Some(("image_proxy_blocked", "unsigned or tampered image URL")),
            });
        }
        let address = crate::secret::b64url_decode(u)
            .and_then(|bytes| String::from_utf8(bytes).ok())
            .ok_or("address")?;
        let url = Url::parse(&address).map_err(|_| "address")?;
        if !matches!(url.scheme(), "http" | "https") {
            return Ok(refusal(ctx, StatusCode::BAD_REQUEST, "Invalid protocol").into());
        }
        self.relayed(address, Source::Proxy, ctx).await
    }

    /// A portal's or a signed address's image, or the 404 for none.
    async fn relayed(
        self: &Arc<Self>,
        address: String,
        source: Source,
        ctx: &Ctx<'_>,
    ) -> Result<Answered, &'static str> {
        let folder = ctx.cache_on.then(|| folder(ctx.folder, ctx.database));
        let key = Key::relay(folder.as_deref(), &address);
        let (image, kind) = match self.image(key, address, source, ctx).await {
            Found::Bytes(bytes) => {
                let kind = sniff(&bytes);
                (Image::Bytes(bytes), kind)
            }
            Found::File(file) => {
                let kind = sniff(&file.head);
                (Image::File(file), kind)
            }
            Found::Node(why) => return Err(why),
            Found::Missing => return Ok(no_image(ctx, MISSING).into()),
            Found::Unreachable => return Ok(no_image(ctx, UNREACHABLE).into()),
        };
        match kind {
            Some(kind) => Ok(self.send(ctx, image, kind, IMAGE_CACHE).await?.into()),
            None => Ok(no_image(ctx, MISSING).into()),
        }
    }

    async fn image(
        self: &Arc<Self>,
        key: Key,
        address: String,
        source: Source,
        ctx: &Ctx<'_>,
    ) -> Found {
        let (me, facts) = (self.clone(), ctx.facts.clone());
        let fetch = move || async move { me.fetch(&address, source, &facts).await };
        self.cache.get(key, fetch).await
    }

    /// One download, with what it means and its line in the log.
    async fn fetch(&self, address: &str, source: Source, facts: &Facts) -> Fetched {
        let Ok(url) = Url::parse(address) else {
            return Fetched::Node("address");
        };
        let count = match source {
            Source::Tmdb => &self.outbound.tmdb,
            Source::Portal => &self.outbound.portal,
            Source::Proxy => &self.outbound.proxy,
        };
        count.fetch_add(1, Ordering::Relaxed);
        let host = match url.port() {
            Some(port) => format!("{}:{port}", url.host_str().unwrap_or("")),
            None => url.host_str().unwrap_or("").to_string(),
        };
        let say = |event: &str, why: &str| {
            crate::log(json!({ "event": event, "host": host, "why": why }));
        };
        let got = tokio::time::timeout(FETCH_LIMIT, self.follow(url, source, facts, &say))
            .await
            .unwrap_or(Err(Failed::Timeout("the whole image").into()));
        // As playlist.ts notes it: any end but a failure on the way.
        let settled = matches!(got, Ok(_) | Err(NoImage::Failed(Failed::Refused { .. })));
        if source == Source::Portal && settled {
            let now = crate::time::now_ms();
            self.outbound.portal_answered.store(now, Ordering::Relaxed);
        }
        match got {
            Ok(Some((bytes, holds))) => Fetched::Image(bytes, holds),
            Ok(None) => Fetched::Missing,
            Err(NoImage::Node(why)) => Fetched::Node(why),
            Err(NoImage::Failed(failed)) => match failed {
                Failed::Refused { .. } => {
                    say("image_refused", &failed.to_string());
                    Fetched::Missing
                }
                // Node speaks some TLS and HTTP that this does not.
                Failed::Tls(_) => Fetched::Node("tls"),
                Failed::Http => Fetched::Node("http"),
                Failed::Busy => Fetched::Node("busy"),
                failed => {
                    say("image_failed", &failed.to_string());
                    Fetched::Unreachable
                }
            },
        }
    }

    /// imageFetch.ts fetchImage: the image at the end of the redirects. Ok(None): something else.
    async fn follow(
        &self,
        mut url: Url,
        source: Source,
        facts: &Facts,
        say: &(impl Fn(&str, &str) + Sync),
    ) -> Result<Option<Whole>, NoImage> {
        let upstream = match source {
            Source::Tmdb => &self.tmdb,
            Source::Portal | Source::Proxy => &self.upstream,
        };
        let mut hop = 0;
        loop {
            let reach = source.reach(&url, hop, facts);
            if reach == Reach::Public {
                // First of all, as Node does: a refused address counts as missing.
                upstream.allowed(&url, reach, facts).await?;
            }
            if url.port().is_some_and(|port| NEVER_PORTS.contains(&port)) {
                return Err(Failed::Address("a port never used").into());
            }
            let ask = Ask {
                method: Method::GET,
                url: &url,
                headers: fetch_headers(),
                body: None,
                reach,
                first_byte: None,
            };
            let got = upstream.open(ask, facts).await?;
            let next = (got.status.is_redirection() && hop < source.hops())
                .then_some(&got.headers)
                .and_then(location);
            if let Some(next) = next {
                url = url
                    .join(&next)
                    .map_err(|_| Failed::Address("a redirect to no address"))?;
                if !matches!(url.scheme(), "http" | "https") {
                    return Err(Failed::Refused { home: false }.into());
                }
                hop += 1;
                continue;
            }
            if !got.status.is_success() {
                if source == Source::Proxy {
                    say("image_status", got.status.as_str());
                }
                return Ok(None);
            }
            let image = self.read_image(got, source).await?;
            if image.is_none() {
                say("image_not_image", "not an image, or too large");
            }
            return Ok(image);
        }
    }

    /// imageFetch.ts readImageBody: the bytes when they are an image within the limit. TMDB's are
    /// taken as they are, as imageCache.ts does.
    async fn read_image(&self, got: Got, source: Source) -> Result<Option<Whole>, NoImage> {
        let most = source.most();
        let declared = got
            .headers
            .get(header::CONTENT_LENGTH)
            .and_then(|v| v.to_str().ok())
            .and_then(|v| v.parse::<u64>().ok());
        let declared = match declared {
            Some(length) => match usize::try_from(length) {
                Ok(length) if length <= most => Some(length),
                _ => return Ok(None),
            },
            None => None,
        };
        let packed = match got.headers.get(header::CONTENT_ENCODING) {
            None => None,
            Some(value) => match value.to_str().map(str::to_ascii_lowercase).as_deref() {
                Ok("" | "identity") => None,
                Ok("gzip" | "x-gzip") => Some(Encoding::Gzip),
                Ok("deflate") => Some(Encoding::Deflate),
                // Not asked for: Node knows some more.
                _ => return Err(NoImage::Node("encoding")),
            },
        };
        // A large image waits for a large place only, holding none of the others.
        let mut large = declared.is_some_and(|length| length > SMALL_BODY);
        let places = if large { &self.large } else { &self.bodies };
        let place = tokio::time::timeout(self.place_wait, places.clone().acquire_owned()).await;
        let mut holds = vec![place.ok().and_then(Result::ok).ok_or(Failed::Busy)?];
        // Found to be large on the way: at once or not at all, for it holds a place already.
        let grow = || {
            let place = self.large.clone().try_acquire_owned();
            place.map_err(|_| Failed::Busy)
        };
        let mut bytes = Vec::with_capacity(declared.unwrap_or(16 * 1024).min(SMALL_BODY));
        let mut body = got.body;
        while let Some(frame) = body.frame().await {
            let frame = frame.map_err(|error| {
                let known = error.downcast_ref::<Failed>().cloned();
                known.unwrap_or(Failed::Closed)
            })?;
            let Ok(data) = frame.into_data() else {
                continue;
            };
            let length = bytes.len() + data.len();
            if length > most {
                return Ok(None);
            }
            if length > SMALL_BODY && !large {
                holds.push(grow()?);
                large = true;
            }
            if let Some(declared) = declared.filter(|_| length > bytes.capacity()) {
                bytes.reserve_exact(declared.max(length) - bytes.len());
            }
            bytes.extend_from_slice(&data);
        }
        drop(body);
        if let Some(coding) = packed {
            let packed = Bytes::from(bytes);
            let mut room = if large { most } else { SMALL_BODY };
            bytes = loop {
                let packed = packed.clone();
                let unpacked = tokio::task::spawn_blocking(move || unpack(&packed, coding, room));
                match unpacked.await.ok().flatten() {
                    Some(plain) if plain.len() <= room => break plain,
                    Some(_) if room == most => return Ok(None),
                    Some(_) => {
                        holds.push(grow()?);
                        room = most;
                    }
                    None => return Err(Failed::Closed.into()),
                }
            };
        }
        if source != Source::Tmdb && sniff(&bytes).is_none() {
            return Ok(None);
        }
        bytes.shrink_to_fit();
        Ok(Some((bytes, holds)))
    }

    /// An image as hapi sends it: whole, one range of it, or compressed.
    async fn send(
        &self,
        ctx: &Ctx<'_>,
        image: Image,
        kind: ImageKind,
        cache_control: &str,
    ) -> Result<Response<Body>, &'static str> {
        let headers = ctx.request.headers;
        let length = image.length();
        // mime-db's `compressible`.
        let negotiates = matches!(kind, ImageKind::Bmp | ImageKind::Ico | ImageKind::Svg)
            && length >= MIN_COMPRESS as u64;
        let encoding = if negotiates {
            accept_encoding(text(headers, header::ACCEPT_ENCODING)).unwrap_or(Encoding::Identity)
        } else {
            Encoding::Identity
        };
        let mut response = Response::new(body::empty());
        dress(&mut response, ctx);
        set(&mut response, header::CONTENT_TYPE, kind.mime());
        set(&mut response, header::CACHE_CONTROL, cache_control);
        if negotiates {
            set(&mut response, header::VARY, "origin,accept-encoding");
        }
        if kind == ImageKind::Svg {
            set(&mut response, header::CONTENT_SECURITY_POLICY, SVG_POLICY);
        }
        if length == 0 {
            *response.status_mut() = StatusCode::NO_CONTENT;
            return Ok(response);
        }
        if encoding != Encoding::Identity {
            let Image::Bytes(bytes) = image else {
                return Err("large");
            };
            let packed = tokio::task::spawn_blocking(move || compress(&bytes, encoding));
            let packed = packed.await.map_err(|_| "compress")?;
            set(&mut response, header::CONTENT_ENCODING, encoding.name());
            set_length(&mut response, packed.len() as u64);
            let packed = self.cache.hold(packed.into()).map_err(|_| "memory")?;
            *response.body_mut() = self.cache.send_bytes(packed);
            return Ok(response);
        }
        set(&mut response, header::ACCEPT_RANGES, "bytes");
        // hapi compares If-Range with an ETag no image has: any one means the whole image.
        let range = text(headers, header::RANGE)
            .filter(|r| !r.is_empty())
            .filter(|_| text(headers, header::IF_RANGE).is_none_or(str::is_empty));
        let (from, count) = match cut(range, length) {
            Cut::Whole => (0, length),
            Cut::Part(from, to) => {
                *response.status_mut() = StatusCode::PARTIAL_CONTENT;
                let place = format!("bytes {from}-{to}/{length}");
                set(&mut response, header::CONTENT_RANGE, &place);
                (from, to - from + 1)
            }
            Cut::None => return Ok(unsatisfiable(ctx, length)),
            Cut::Odd => return Err("range"),
        };
        *response.body_mut() = match image {
            Image::Bytes(bytes) => {
                let (from, count) = (from as usize, count as usize);
                self.cache.send_bytes(bytes.slice(from..from + count))
            }
            Image::File(file) => {
                let sent = self.cache.send_file(&file, from, count).await;
                sent.ok_or("file_gone")?
            }
        };
        set_length(&mut response, count);
        Ok(response)
    }
}

/// The addresses given to Node because this side is full, each with its host and when.
#[derive(Default)]
struct Overflow(Mutex<HashMap<String, (String, Instant)>>);

impl Overflow {
    /// Whether Node may have this one: it does already, or there is room for one more.
    fn admits(&self, asked: &Asked) -> bool {
        let (host, address) = match asked {
            Asked::Tmdb { size, file } => {
                ("tmdb".to_string(), format!("{}/{file}", stored_size(size)))
            }
            Asked::Portal { path } => ("portal".to_string(), path.clone()),
            Asked::Proxy { u, .. } => {
                let u = u.clone().unwrap_or_default();
                let url = crate::secret::b64url_decode(&u)
                    .and_then(|bytes| String::from_utf8(bytes).ok())
                    .and_then(|address| Url::parse(&address).ok());
                let host = url.and_then(|url| url.host_str().map(str::to_string));
                (host.unwrap_or_default(), u)
            }
        };
        let address = format!("{host} {address}");
        let mut given = self.0.lock().unwrap_or_else(PoisonError::into_inner);
        given.retain(|_, (_, at)| at.elapsed() < OVERFLOW_FOR);
        if given.contains_key(&address) {
            return true;
        }
        let same_host = given.values().filter(|(h, _)| *h == host).count();
        if given.len() >= OVERFLOW_ALL || same_host >= OVERFLOW_HOST {
            return false;
        }
        given.insert(address, (host, Instant::now()));
        true
    }
}

enum Image {
    Bytes(Bytes),
    File(OnDisk),
}

impl Image {
    fn length(&self) -> u64 {
        match self {
            Image::Bytes(bytes) => bytes.len() as u64,
            Image::File(file) => file.length,
        }
    }
}

/// The headers Node's fetch sends (recorded as `sent`), so that no host sees a new kind of client.
fn fetch_headers() -> HeaderMap {
    let mut headers = HeaderMap::new();
    for (name, value) in [
        ("accept", "*/*"),
        ("accept-language", "*"),
        ("sec-fetch-mode", "cors"),
        ("user-agent", "node"),
        ("accept-encoding", "gzip, deflate"),
    ] {
        headers.insert(name, HeaderValue::from_static(value));
    }
    headers
}

/// Location as fetch gives it: each byte a character. None when it is absent or empty.
fn location(headers: &HeaderMap) -> Option<String> {
    let value = headers.get(header::LOCATION)?.as_bytes();
    (!value.is_empty()).then(|| value.iter().map(|b| char::from(*b)).collect())
}

/// The bytes unpacked, one more than `most` at the end of it; None when they cannot be.
fn unpack(bytes: &[u8], coding: Encoding, most: usize) -> Option<Vec<u8>> {
    let mut out = Vec::new();
    let most = most as u64 + 1;
    let read = match coding {
        Encoding::Identity => return Some(bytes.to_vec()),
        Encoding::Gzip => flate2::read::MultiGzDecoder::new(bytes)
            .take(most)
            .read_to_end(&mut out),
        // Some servers send it without its zlib header; fetch looks at the first byte too.
        Encoding::Deflate if bytes.first().is_some_and(|b| b & 0x0f == 8) => {
            flate2::read::ZlibDecoder::new(bytes)
                .take(most)
                .read_to_end(&mut out)
        }
        Encoding::Deflate => flate2::read::DeflateDecoder::new(bytes)
            .take(most)
            .read_to_end(&mut out),
    };
    read.is_ok().then_some(out)
}

enum Cut {
    Whole,
    Part(u64, u64),
    /// 416.
    None,
    /// Left to Node.
    Odd,
}

/// @hapi/ammo's reading of a Range, for a body of `length` bytes (never 0).
fn cut(range: Option<&str>, length: u64) -> Cut {
    let Some(range) = range else {
        return Cut::Whole;
    };
    let Some(list) = RANGES.captures(range).and_then(|c| c.get(1)) else {
        return Cut::None;
    };
    let last = length - 1;
    let mut parts = Vec::new();
    for part in list.as_str().split(',') {
        let Some((from, to)) = part.trim().split_once('-') else {
            return Cut::Odd;
        };
        // Beyond this JavaScript's numbers lose digits.
        if from.len() > 15 || to.len() > 15 {
            return Cut::Odd;
        }
        let number = |text: &str| text.parse::<u64>().unwrap_or(0);
        let (from, to) = match (from.is_empty(), to.is_empty()) {
            (false, false) => (number(from), number(to).min(last)),
            (false, true) => (number(from), last),
            (true, _) if number(to) > length => return Cut::Odd,
            (true, _) => (length - number(to), last),
        };
        if from > to {
            return Cut::None;
        }
        parts.push((from, to));
    }
    // Ranges that touch are one; ammo takes the later one's end, whatever the earlier one's.
    parts.sort_by_key(|(from, _)| *from);
    while let Some((from, to)) = parts.pop() {
        match parts.last_mut() {
            Some(before) if from <= before.1 + 1 => before.1 = to,
            // More than one: hapi sends the whole.
            Some(_) => return Cut::Whole,
            None => return Cut::Part(from, to),
        }
    }
    Cut::Whole
}

fn text(headers: &HeaderMap, name: HeaderName) -> Option<&str> {
    headers.get(name).and_then(|v| v.to_str().ok())
}

/// The headers an answer depends on are there once at most, and readable.
fn readable(headers: &HeaderMap) -> Option<()> {
    for name in [
        header::RANGE,
        header::IF_RANGE,
        header::ORIGIN,
        header::ACCEPT_ENCODING,
    ] {
        let mut values = headers.get_all(name).iter();
        if let Some(value) = values.next() {
            value.to_str().ok()?;
        }
        if values.next().is_some() {
            return None;
        }
    }
    Some(())
}

/// Equal, in a time that does not tell where they differ.
fn same(a: &[u8], b: &[u8]) -> bool {
    a.len() == b.len() && a.iter().zip(b).fold(0, |all, (a, b)| all | (a ^ b)) == 0
}

fn full(bytes: Bytes) -> Body {
    Full::new(bytes)
        .map_err(|never| match never {})
        .boxed_unsync()
}

fn set(response: &mut Response<Body>, name: HeaderName, value: &str) {
    if let Ok(value) = HeaderValue::from_str(value) {
        response.headers_mut().insert(name, value);
    }
}

fn set_length(response: &mut Response<Body>, length: u64) {
    response
        .headers_mut()
        .insert(header::CONTENT_LENGTH, length.into());
}

/// hapi's CORS headers.
fn cors(response: &mut Response<Body>, ctx: &Ctx<'_>) {
    set(response, header::VARY, "origin");
    if let Some(origin) = text(ctx.request.headers, header::ORIGIN) {
        set(response, header::ACCESS_CONTROL_ALLOW_ORIGIN, origin);
    }
    set(response, header::ACCESS_CONTROL_EXPOSE_HEADERS, EXPOSED);
}

/// What every /api answer carries: CORS, the security headers and the stamp.
fn dress(response: &mut Response<Body>, ctx: &Ctx<'_>) {
    // Made once, in api.rs; what depends on its JSON body is replaced or taken off.
    let mut like = api::answer(&ctx.request, ctx.stamp, StatusCode::OK, String::new());
    for name in [
        header::CONTENT_TYPE,
        header::CONTENT_LENGTH,
        header::ACCEPT_RANGES,
    ] {
        like.headers_mut().remove(name);
    }
    std::mem::swap(response.headers_mut(), like.headers_mut());
}

/// A short text answer: hapi's type for one is HTML.
fn plain(ctx: &Ctx<'_>, status: StatusCode, text: &'static str) -> Response<Body> {
    let mut response = Response::new(full(Bytes::from_static(text.as_bytes())));
    *response.status_mut() = status;
    dress(&mut response, ctx);
    set(
        &mut response,
        header::CONTENT_TYPE,
        "text/html; charset=utf-8",
    );
    set(&mut response, header::CACHE_CONTROL, NO_CACHE);
    set_length(&mut response, text.len() as u64);
    response
}

/// library/stream.ts: TMDB answers itself.
fn at_tmdb(ctx: &Ctx<'_>, size: &str, file: &str) -> Response<Body> {
    let mut response = plain(ctx, StatusCode::FOUND, "");
    let place = format!("https://image.tmdb.org/t/p/{size}/{file}");
    set(&mut response, header::LOCATION, &place);
    response
}

fn refusal(ctx: &Ctx<'_>, status: StatusCode, message: &str) -> Response<Body> {
    let json = format!("{{\"success\":false,\"message\":\"{message}\"}}");
    api::answer(&ctx.request, ctx.stamp, status, json)
}

/// playlist.ts noImage.
fn no_image(ctx: &Ctx<'_>, cache_control: &str) -> Response<Body> {
    let mut response = refusal(ctx, StatusCode::NOT_FOUND, "Image not found");
    set(&mut response, header::CACHE_CONTROL, cache_control);
    response
}

/// hapi's own 416: made after the extensions ran, so without their headers.
fn unsatisfiable(ctx: &Ctx<'_>, length: u64) -> Response<Body> {
    const JSON: &str = r#"{"statusCode":416,"error":"Requested Range Not Satisfiable","message":"Requested Range Not Satisfiable"}"#;
    let mut response = Response::new(full(Bytes::from_static(JSON.as_bytes())));
    *response.status_mut() = StatusCode::RANGE_NOT_SATISFIABLE;
    cors(&mut response, ctx);
    let place = format!("bytes */{length}");
    set(&mut response, header::CONTENT_RANGE, &place);
    set(
        &mut response,
        header::CONTENT_TYPE,
        "application/json; charset=utf-8",
    );
    set(&mut response, header::CACHE_CONTROL, NO_CACHE);
    set_length(&mut response, JSON.len() as u64);
    response
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::upstream::Detour;
    use portalcast_base::testing::TempFolder;
    use portalcast_net::testing::{names, recorded_images as recorded};
    use sha1::{Digest, Sha1};
    use std::collections::BTreeMap;
    use std::time::SystemTime;
    use tokio::io::{AsyncReadExt, AsyncWriteExt};
    use tokio::net::{TcpListener, TcpStream};

    const LIMIT: usize = 64 * MB;

    /// A recorded body: `b64`, then `zeros` zero bytes.
    fn body_of(page: &Value) -> Vec<u8> {
        let head = page["b64"].as_str().unwrap_or("");
        let mut bytes = crate::crypto::base64_decode(head).unwrap();
        let zeros = page["zeros"].as_u64().unwrap_or(0) as usize;
        bytes.resize(bytes.len() + zeros, 0);
        bytes
    }

    fn sha1(bytes: &[u8]) -> String {
        let hash = Sha1::digest(bytes);
        hash.iter().map(|b| format!("{b:02x}")).collect()
    }

    /// The recorded network: each connection asks for `pages` by Host and path.
    struct Network {
        pages: Value,
        asked: Mutex<Vec<String>>,
        /// The first request's headers.
        sent: Mutex<Option<BTreeMap<String, String>>>,
    }

    impl Network {
        async fn start(pages: Value) -> (Arc<Network>, u16) {
            let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
            let port = listener.local_addr().unwrap().port();
            let network = Arc::new(Network {
                pages,
                asked: Mutex::default(),
                sent: Mutex::default(),
            });
            let served = network.clone();
            tokio::spawn(async move {
                while let Ok((tcp, _)) = listener.accept().await {
                    let network = served.clone();
                    tokio::spawn(async move { network.serve(tcp).await });
                }
            });
            (network, port)
        }

        /// Answers until the other side leaves, or a page is cut.
        async fn serve(&self, mut tcp: TcpStream) -> Option<()> {
            let mut got = Vec::new();
            loop {
                while !got.ends_with(b"\r\n\r\n") {
                    if tcp.read_buf(&mut got).await.ok()? == 0 {
                        return None;
                    }
                }
                let text = String::from_utf8(std::mem::take(&mut got)).ok()?;
                let mut lines = text.trim_end().split("\r\n");
                let path = lines.next()?.split(' ').nth(1)?;
                let headers: BTreeMap<String, String> = lines
                    .filter_map(|l| l.split_once(": "))
                    .map(|(k, v)| (k.to_string(), v.to_string()))
                    .collect();
                let key = format!("{}{path}", headers["host"]);
                self.asked.lock().unwrap().push(format!("GET {key}"));
                self.sent.lock().unwrap().get_or_insert(headers);
                self.page(&mut tcp, &self.pages[&key]).await?;
            }
        }

        async fn page(&self, tcp: &mut TcpStream, page: &Value) -> Option<()> {
            let usual = if page.is_null() { 404 } else { 200 };
            let status = page["status"].as_u64().unwrap_or(usual);
            let mut head = format!("HTTP/1.1 {status} Recorded\r\n");
            for (name, value) in page["headers"].as_object().into_iter().flatten() {
                head += &format!("{name}: {}\r\n", value.as_str()?);
            }
            let body = body_of(page);
            let cut = page["cut"] == true;
            if page["chunked"] == true {
                head += "transfer-encoding: chunked\r\n\r\n";
                tcp.write_all(head.as_bytes()).await.ok()?;
                for part in body.chunks(MB) {
                    let size = format!("{:x}\r\n", part.len());
                    tcp.write_all(size.as_bytes()).await.ok()?;
                    tcp.write_all(part).await.ok()?;
                    tcp.write_all(b"\r\n").await.ok()?;
                }
                return tcp.write_all(b"0\r\n\r\n").await.ok();
            }
            if status != 204 {
                let length = body.len() + if cut { 100 } else { 0 };
                head += &format!("content-length: {length}\r\n");
            }
            head += "\r\n";
            tcp.write_all(head.as_bytes()).await.ok()?;
            tcp.write_all(&body).await.ok()?;
            (!cut).then_some(())
        }
    }

    fn files_in(folder: &Path, under: &str, out: &mut Vec<(String, u64, String)>) {
        for entry in std::fs::read_dir(folder).into_iter().flatten().flatten() {
            let name = format!("{under}{}", entry.file_name().to_string_lossy());
            if entry.path().is_dir() {
                files_in(&entry.path(), &format!("{name}/"), out);
            } else {
                let bytes = std::fs::read(entry.path()).unwrap();
                out.push((name, bytes.len() as u64, sha1(&bytes)));
            }
        }
    }

    fn header_map(value: &Value) -> HeaderMap {
        let mut headers = HeaderMap::new();
        for (name, value) in value.as_object().into_iter().flatten() {
            headers.insert(
                HeaderName::from_bytes(name.as_bytes()).unwrap(),
                value.as_str().unwrap().parse().unwrap(),
            );
        }
        headers
    }

    /// The recorded address, signed with this test's secret.
    fn signed(url: &str, secret: &Secret) -> String {
        let Some(u) = url
            .split(['?', '&'])
            .find_map(|p| p.strip_prefix("u=").or(p.strip_prefix("%75=")))
        else {
            return url.to_string();
        };
        url.replace("SIGNED", &secret.image_proxy_signature(u))
    }

    /// Every recorded request, in order, on the recorded network: status, headers, bytes, what was
    /// asked of the network, the security event, and the files left in the folder.
    #[tokio::test]
    async fn images_are_answered_as_node_answers_them() {
        let all = recorded();
        let (network, port) = Network::start(all["pages"].clone()).await;
        let dead = all["dead"].as_array().unwrap().iter();
        let detour = Detour {
            port,
            dead: dead.map(|a| a.as_str().unwrap().parse().unwrap()).collect(),
            connected: Arc::default(),
        };
        let connected = detour.connected.clone();
        let upstream = Upstream::detoured(names(&all), Limits::IMAGES, detour);
        let images = Images::with(upstream.clone(), upstream, LIMIT, true);
        let secret = Secret::from_value("a test's own");
        let stamp = Stamp {
            iptv: "online".into(),
            ..Stamp::default()
        };
        let (mut answered, mut left) = (0, 0);
        // Every mismatch, told together at the end.
        let mut wrong: Vec<String> = Vec::new();
        fn differ(wrong: &mut Vec<String>, what: String, got: &Value, want: &Value) {
            if got != want {
                wrong.push(format!("{what}: got {got}, Node {want}"));
            }
        }
        for scenario in all["scenarios"].as_array().unwrap() {
            let head = &scenario["head"];
            let about = head["name"].as_str().unwrap();
            let folder = TempFolder::new(&about.replace(' ', "-"));
            for seed in head["seeds"].as_array().unwrap() {
                let file = folder.0.join(seed["file"].as_str().unwrap());
                std::fs::create_dir_all(file.parent().unwrap()).unwrap();
                std::fs::write(&file, body_of(seed)).unwrap();
                let age = Duration::from_secs_f64(seed["ageDays"].as_f64().unwrap() * 86_400.0);
                let file = std::fs::File::options().write(true).open(&file).unwrap();
                file.set_modified(SystemTime::now() - age).unwrap();
            }
            let facts = Arc::new(Facts::from_json(&head["facts"]).unwrap());
            for case in scenario["cases"].as_array().unwrap() {
                let name = format!("{about}: {}", case["name"]);
                network.asked.lock().unwrap().clear();
                let method: Method = case["method"].as_str().unwrap_or("GET").parse().unwrap();
                let url = signed(case["url"].as_str().unwrap(), &secret);
                let (path, query) = match url.split_once('?') {
                    Some((path, query)) => (path, Some(query)),
                    None => (url.as_str(), None),
                };
                let headers = header_map(&case["headers"]);
                let ctx = Ctx {
                    request: api::Asked {
                        method: &method,
                        headers: &headers,
                        secure: false,
                    },
                    stamp: Some(&stamp),
                    facts: facts.clone(),
                    secret: &secret,
                    cache_on: head["gb"].as_f64().unwrap() > 0.0,
                    folder: folder.0.to_str().unwrap(),
                    database: Path::new("unused.db"),
                };
                let got = match Asked::read(&method, path, query) {
                    None => Err("shape"),
                    Some(asked) => images.answer(&asked, &ctx).await,
                };
                if case["left"] == true {
                    if got.is_ok() {
                        wrong.push(format!("{name}: not left to Node"));
                    }
                    left += 1;
                    continue;
                }
                let got = match got {
                    Ok(got) => got,
                    Err(why) => {
                        wrong.push(format!("{name}: left to Node, {why}"));
                        continue;
                    }
                };
                let want = &case["answer"];
                let status = Value::from(got.response.status().as_u16());
                differ(
                    &mut wrong,
                    format!("{name}, status"),
                    &status,
                    &want["status"],
                );
                let event = match got.event {
                    Some((kind, detail)) => json!([kind, detail]),
                    None => Value::Null,
                };
                let wanted = match case["events"].get(0) {
                    Some(e) => json!([e["kind"], e["detail"]]),
                    None => Value::Null,
                };
                differ(&mut wrong, format!("{name}, event"), &event, &wanted);
                let mut headers: BTreeMap<String, String> = got
                    .response
                    .headers()
                    .iter()
                    .map(|(k, v)| (k.to_string(), v.to_str().unwrap().to_string()))
                    .collect();
                let mut wanted: BTreeMap<String, String> =
                    serde_json::from_value(want["headers"].clone()).unwrap();
                // Framing is the connection's: hapi sends compressed answers in chunks.
                for h in [&mut headers, &mut wanted] {
                    h.remove("transfer-encoding");
                    if h.contains_key("content-encoding") {
                        h.remove("content-length");
                    }
                }
                let stamped = headers.remove("x-iptv").is_some();
                differ(
                    &mut wrong,
                    format!("{name}, headers"),
                    &json!(headers),
                    &json!(wanted),
                );
                let stamps = want["stamp"].as_array().unwrap();
                if stamped == stamps.is_empty() {
                    wrong.push(format!("{name}: the stamp"));
                }
                let bytes = match got.response.into_body().collect().await {
                    Ok(bytes) => bytes.to_bytes(),
                    Err(error) => {
                        wrong.push(format!("{name}: the body broke off, {error}"));
                        continue;
                    }
                };
                let bytes = match headers.get("content-encoding").map(String::as_str) {
                    None => bytes.to_vec(),
                    Some("gzip") => unpack(&bytes, Encoding::Gzip, MAX_TMDB).unwrap(),
                    Some(_) => unpack(&bytes, Encoding::Deflate, MAX_TMDB).unwrap(),
                };
                let body = json!([bytes.len(), sha1(&bytes)]);
                let wanted = json!([want["length"], want["sha1"]]);
                differ(&mut wrong, format!("{name}, body"), &body, &wanted);
                let asked = Value::from(network.asked.lock().unwrap().clone());
                differ(&mut wrong, format!("{name}, asked"), &asked, &case["asked"]);
                answered += 1;
            }
            while !images.cache.at_rest() {
                tokio::time::sleep(Duration::from_millis(5)).await;
            }
            let mut files = Vec::new();
            files_in(&folder.0, "", &mut files);
            files.sort();
            // Node keeps an empty answer too; here it is asked again.
            let mut wanted: Vec<(String, u64, String)> = head["files"]
                .as_array()
                .unwrap()
                .iter()
                .map(|f| {
                    let text = |key: &str| f[key].as_str().unwrap().to_string();
                    (text("file"), f["length"].as_u64().unwrap(), text("sha1"))
                })
                .filter(|(_, length, _)| *length > 0)
                .collect();
            wanted.sort();
            differ(
                &mut wrong,
                format!("{about}, files"),
                &json!(files),
                &json!(wanted),
            );
            for seed in head["seeds"].as_array().unwrap() {
                let file = folder.0.join(seed["file"].as_str().unwrap());
                let age = std::fs::metadata(file).unwrap().modified().unwrap();
                let fresh = age.elapsed().is_ok_and(|a| a < Duration::from_secs(3600));
                let touched = head["touched"].as_array().unwrap();
                if fresh != touched.contains(&seed["file"]) {
                    wrong.push(format!("{about}, the time of {}", seed["file"]));
                }
            }
        }
        assert!(
            wrong.is_empty(),
            "{} wrong:\n{}",
            wrong.len(),
            wrong.join("\n")
        );
        assert!(answered >= 200, "{answered} answered");
        assert!(left >= 9, "{left} left to Node");
        // The same headers as fetch sends, and no address but the checked ones.
        let sent = network.sent.lock().unwrap().clone().unwrap();
        let mut wanted: BTreeMap<String, String> =
            serde_json::from_value(all["sent"].clone()).unwrap();
        wanted.remove("connection");
        assert_eq!(sent, wanted);
        let portal: std::net::IpAddr = "192.168.1.5".parse().unwrap();
        let playlist: std::net::IpAddr = "192.168.1.7".parse().unwrap();
        for address in connected.lock().unwrap().iter() {
            assert!(
                !crate::private_address::is_not_public(*address)
                    || [portal, playlist].contains(address),
                "{address}"
            );
        }
        let told = images.outbound().unwrap();
        assert!(told["counts"]["tmdb image"].as_u64().unwrap() > 5);
        assert!(told["portalAnsweredAt"].as_u64().unwrap() > 0);
        assert!(images.outbound().is_none());
    }

    /// Asks for a portal image with nothing else about the request: status and Cache-Control.
    async fn ask(images: &Arc<Images>, facts: &Arc<Facts>, path: &str) -> Result<String, String> {
        let secret = Secret::from_value("a test's own");
        let headers = HeaderMap::new();
        let ctx = Ctx {
            request: api::Asked {
                method: &Method::GET,
                headers: &headers,
                secure: false,
            },
            stamp: None,
            facts: facts.clone(),
            secret: &secret,
            cache_on: false,
            folder: "",
            database: Path::new("unused.db"),
        };
        let asked = Asked::Portal { path: path.into() };
        let answered = images.answer(&asked, &ctx).await.map_err(str::to_string)?;
        let kept = answered.response.headers()[header::CACHE_CONTROL].to_str();
        let status = answered.response.status().as_u16();
        Ok(format!("{status} {}", kept.unwrap()))
    }

    /// The recorded network again, with a short wait for a place.
    async fn full_house(limits: Limits) -> (Arc<Images>, Arc<Facts>) {
        let all = recorded();
        let (_, port) = Network::start(all["pages"].clone()).await;
        let detour = Detour {
            port,
            dead: Vec::new(),
            connected: Arc::default(),
        };
        let upstream = Upstream::detoured(names(&all), limits, detour);
        let mut images = Images::with(upstream.clone(), upstream, LIMIT, true);
        Arc::get_mut(&mut images).unwrap().place_wait = Duration::from_millis(50);
        let facts = Facts::from_json(&all["scenarios"][0]["head"]["facts"]).unwrap();
        (images, Arc::new(facts))
    }

    /// Slow hosts hold every place: Node gets the image, not the app a 404 it keeps.
    #[tokio::test]
    async fn no_place_for_a_body_is_nodes() {
        let (images, facts) = full_house(Limits::IMAGES).await;
        let ok = Ok("200 public, max-age=2592000".to_string());
        let busy = Err("busy".to_string());
        let every = u32::try_from(BODIES).unwrap();
        let taken = images.bodies.clone().acquire_many_owned(every).await;
        assert_eq!(ask(&images, &facts, "logos/one.png").await, busy);
        // A large one has places of its own.
        assert_eq!(ask(&images, &facts, "logos/mid.png").await, ok);
        drop(taken);
        assert_eq!(ask(&images, &facts, "logos/one.png").await, ok);
        let every = u32::try_from(LARGE_BODIES).unwrap();
        let taken = images.large.clone().acquire_many_owned(every).await;
        assert_eq!(ask(&images, &facts, "logos/exact.png").await, busy);
        // Its size is not declared: found out on the way, and it does not wait.
        assert_eq!(ask(&images, &facts, "logos/over.png").await, busy);
        assert_eq!(ask(&images, &facts, "logos/bomb.png").await, busy);
        assert_eq!(ask(&images, &facts, "logos/gzip.svg").await, ok);
        drop(taken);
        assert_eq!(images.bodies.available_permits(), BODIES);
        assert_eq!(images.large.available_permits(), LARGE_BODIES);
    }

    #[tokio::test]
    async fn no_turn_at_the_host_is_nodes() {
        let none = Limits {
            per_host: 0,
            turn: Duration::from_millis(20),
            ..Limits::IMAGES
        };
        let (images, facts) = full_house(none).await;
        let busy = Err("busy".to_string());
        assert_eq!(ask(&images, &facts, "logos/one.png").await, busy);
        for i in 1..OVERFLOW_HOST {
            assert_eq!(ask(&images, &facts, &format!("{i}.png")).await, busy);
        }
        // Node has enough of this host's; one it was given already may be asked for again.
        let later = Ok("404 public, max-age=5".to_string());
        assert_eq!(ask(&images, &facts, "one-more.png").await, later);
        assert_eq!(ask(&images, &facts, "logos/one.png").await, busy);
    }

    #[test]
    fn node_gets_a_bounded_overflow() {
        let overflow = Overflow::default();
        let mut given = 0;
        for host in 0..10 {
            for i in 0..40 {
                let address = format!("http://h{host}.invalid/{i}.png");
                let asked = Asked::Proxy {
                    u: Some(crate::secret::b64url(address.as_bytes())),
                    s: None,
                };
                given += usize::from(overflow.admits(&asked));
            }
            assert!(given <= OVERFLOW_HOST * (host + 1), "{given}");
        }
        assert_eq!(given, OVERFLOW_ALL);
    }

    #[test]
    fn other_paths_are_left() {
        let read = |path: &str| Asked::read(&Method::GET, path, None);
        for path in [
            "/api/images",
            "/api/images/",
            "/api/images/local",
            "/api/imagesnone1",
            "/api/images/a/./b.png",
            "/api/images/%74mdb/w500/abcd.jpg",
            "/api/images/tmdb/w500/abc%64.jpg",
            "/api/images/a%E6.png",
            "/api/v2/movies",
        ] {
            assert_eq!(read(path), None, "{path}");
        }
        let portal = |path: &str| Some(Asked::Portal { path: path.into() });
        assert_eq!(read("/api/images/a+b%20c.png"), portal("a+b c.png"));
        assert_eq!(read("/api/images/tmdb/x.png"), portal("tmdb/x.png"));
    }
}
