//! Requests to addresses that come from the provider (images, later the video relays): each
//! host is looked up once, its addresses are checked (src/infra/upstreamGuard.ts), and the
//! connection goes to an address that was checked. http_out.rs stays for Google and Jellyfin.
//!
//! - **Bodies stream both ways.** `Got::body` gives the bytes as they arrive and is asked for more
//!   only when its reader is; an upload is an `Ask::body`. Nothing is collected here.
//! - **Redirects are the caller's.** `open` answers with the 3xx; the caller reads Location and
//!   opens the next address, which is checked again.
//! - **Connections are kept** per scheme, host and port when an answer was read to its end, and
//!   closed after `Limits::idle_for`. One is used again only if its address would be allowed now, so
//!   a setting or provider change needs no signal here.
//! - **Limits**: requests at once per host and in all, and times for the turn, the connection,
//!   the first byte and a silent body. A reader that is slow itself is never cut off.
//! - **Cancellation**: dropping the future of `open`, or `Got::body` before its end, closes the
//!   connection at once.
//! - `Failed` never holds an address or a host name.
//!
//! - **An outbound proxy** is followed without Node (outbound_way.rs).
//!
//! Left to Node, where there is one: installs whose environment changes how Node connects (an outbound proxy,
//! other certificate rules): `environment_is_direct`, and `Facts::direct` for what only Node read (.env).
//!
//! Unlike Node: names are asked without ADDRCONFIG (the standard library offers no choice), so a
//! machine without IPv6 may try an IPv6 address first; it fails at once and the next one is used.

use crate::body::{self, Body, BoxError};
use crate::env_file::is_alone;
use crate::outbound_way::{By, Near, Proxy, Ways, near};
use crate::private_address::{is_home, is_link_local, is_not_public, is_public_v4};
use bytes::Bytes;
use hyper::body::{Body as _, Frame, Incoming, SizeHint};
use hyper::client::conn::http1::{Builder, SendRequest};
use hyper::header::{self, HeaderMap, HeaderValue};
use hyper::{Method, Request, StatusCode, Uri};
use hyper_util::rt::TokioIo;
use serde_json::Value;
use std::collections::{HashMap, HashSet};
use std::net::{IpAddr, ToSocketAddrs};
use std::pin::Pin;
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::{Arc, LazyLock, Mutex, MutexGuard, PoisonError};
use std::task::{Context, Poll};
use std::time::Duration;
use tokio::io::{AsyncRead, AsyncWrite};
use tokio::net::TcpStream;
use tokio::sync::{OnceCell, OwnedSemaphorePermit, Semaphore};
use tokio::task::JoinSet;
use tokio::time::{Instant, Sleep, sleep, timeout};
use url::Url;

/// A lookup's answer is used this long (upstreamGuard.ts KEEP_MS, KEEP_MAX).
const KEEP: Duration = Duration::from_secs(30);
const KEEP_MAX: usize = 500;
/// Lookups at once: each holds a blocking thread until the name server answers.
const LOOKUPS: usize = 4;
const LOOKUP_LIMIT: Duration = Duration::from_secs(15);
/// The wait for one of those places, before that.
const LOOKUP_TURN: Duration = Duration::from_secs(5);
/// Behind an outbound proxy a name that is not answered for in this time counts as one without an address. As long at
/// most is the wait for a turn before that.
const PROXIED_LOOKUP: Duration = Duration::from_secs(3);
/// The next address is tried after this long without a connection; the first try goes on.
const HEAD_START: Duration = Duration::from_millis(250);
/// Hosts remembered before the unused ones are forgotten.
const HOSTS_MAX: usize = 256;

fn locked<T>(mutex: &Mutex<T>) -> MutexGuard<'_, T> {
    mutex.lock().unwrap_or_else(PoisonError::into_inner)
}

/// Why there is no answer. Never holds an address or a name: it may be logged as it is.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Failed {
    /// Every address of the host is one it may not lead to. `home`: Admin › Settings › Security ›
    /// "Allow streams from the home network" would allow it.
    Refused {
        home: bool,
    },
    /// The name has no address, or the name server did not answer.
    Lookup,
    Connect(String),
    /// Nothing within the time for this step.
    Timeout(&'static str),
    /// Too many requests at once, to this host or in all, for too long.
    Busy,
    /// Not an http(s) address, or one with an account in it.
    Address(&'static str),
    Tls(&'static str),
    /// The outbound proxy did not let it through.
    Proxy(String),
    /// Not HTTP as hyper reads it.
    Http,
    /// The connection ended before the answer did.
    Closed,
}

impl std::fmt::Display for Failed {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Failed::Refused { home: true } => f.write_str("leads to the home network"),
            Failed::Refused { home: false } => f.write_str("leads to an address not allowed"),
            Failed::Lookup => f.write_str("the name has no address"),
            Failed::Connect(why) => write!(f, "could not connect: {why}"),
            Failed::Timeout(step) => write!(f, "timed out: {step}"),
            Failed::Busy => f.write_str("too many requests at once"),
            Failed::Address(why) => write!(f, "address not usable: {why}"),
            Failed::Tls(why) => write!(f, "TLS failed: {why}"),
            Failed::Proxy(why) => write!(f, "the outbound proxy: {why}"),
            Failed::Http => f.write_str("the answer is not HTTP"),
            Failed::Closed => f.write_str("the connection closed early"),
        }
    }
}

impl std::error::Error for Failed {}

/// A host name as compared (upstreamGuard.ts hostKey): lower case, no brackets, no dots at its end (Node takes one away).
pub fn host_key(host: &str) -> String {
    let lower = host.to_lowercase();
    let name = lower.strip_prefix('[').unwrap_or(&lower);
    let name = name.strip_suffix(']').unwrap_or(name);
    name.trim_end_matches('.').to_string()
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Place {
    /// As host_key gives it.
    pub host: String,
    pub port: u16,
}

/// What Node says about the active provider (the answer stamp's `upstream`; never the playlist
/// link, which holds the account).
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct Facts {
    /// `http(s)://hostname:port` as playlist.ts writes it before a portal image's path. The image's
    /// file name is a hash of this text: the port is there even when it is the usual one.
    pub base: String,
    /// The provider's own address: the portal, or where the M3U profile's playlist is.
    pub provider: Option<Place>,
    /// The M3U profile's own guide link: that host and port only.
    pub guide: Option<Place>,
    /// False when Node reaches the internet in a way this does not follow.
    pub direct: bool,
    /// The active profile (config/profileSlots.ts), for what is kept of its channels. None: an older
    /// Node does not say.
    pub slot: Option<u64>,
}

impl Facts {
    /// `{base, provider: {host, port} | null, guide: {host, port} | null, direct, slot?}`.
    pub fn from_json(value: &Value) -> Option<Facts> {
        let place = |key: &str| match value.get(key) {
            None | Some(Value::Null) => Some(None),
            Some(v) => Some(Some(Place {
                host: v.get("host")?.as_str()?.to_string(),
                port: u16::try_from(v.get("port")?.as_u64()?).ok()?,
            })),
        };
        Some(Facts {
            base: value.get("base")?.as_str()?.to_string(),
            provider: place("provider")?,
            guide: place("guide")?,
            direct: value.get("direct")?.as_bool()?,
            slot: value.get("slot").and_then(Value::as_u64),
        })
    }

    /// upstreamGuard.ts isProviderHost: the provider's own host, on any port.
    pub fn is_provider_host(&self, host: &str) -> bool {
        self.provider
            .as_ref()
            .is_some_and(|p| p.host == host_key(host))
    }

    fn is_guide(&self, host: &str, port: u16) -> bool {
        self.guide
            .as_ref()
            .is_some_and(|g| g.host == host && g.port == port)
    }
}

/// The time of day in ms that an area reads, in tests a made one.
pub type Clock = Arc<dyn Fn() -> u64 + Send + Sync>;

/// Whether this process fetches the online lists (Home, Sports): not when `RUST_LEAVE` names the area (`left`), and not
/// where Node reaches the internet through a proxy or with its own certificates, which this does not follow.
pub fn allowed(left: bool) -> bool {
    !left && environment_is_direct()
}

/// Whether this program reaches others as the environment wants it: with Node, only when that is directly and with the
/// usual certificates; without Node, whatever it says (outbound_way.rs, http_out.rs).
pub fn environment_is_direct() -> bool {
    is_alone() || direct_in(|name| std::env::var(name).ok())
}

/// Whether an address names an account (`http://name:password@host/`).
pub fn has_account(url: &Url) -> bool {
    !url.username().is_empty() || url.password().is_some()
}

fn direct_in(get: impl Fn(&str) -> Option<String>) -> bool {
    let set = |name: &str| get(name).is_some_and(|v| !v.is_empty());
    let proxied = ["HTTP_PROXY", "HTTPS_PROXY", "ALL_PROXY"]
        .iter()
        .any(|name| set(name) || set(&name.to_lowercase()));
    !proxied
        && !set("NODE_USE_ENV_PROXY")
        && !set("NODE_EXTRA_CA_CERTS")
        && get("NODE_TLS_REJECT_UNAUTHORIZED").as_deref() != Some("0")
}

/// Where a request may lead.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Reach {
    /// Anywhere: an address this server's own configuration names.
    Trusted,
    /// The public internet only (imageFetch.ts).
    Public,
    /// The relays' rule (upstreamGuard.ts allowedAddresses): the provider's own host anywhere; any
    /// other where it is public, or on the home network when the setting `homeNetworkStreams` or a
    /// provider that is there itself allows it; this machine never, unless it is the provider.
    Relay { home_network: bool },
}

type Found = Result<Arc<[IpAddr]>, Failed>;
type Lookup = Arc<dyn Fn(&str) -> std::io::Result<Vec<IpAddr>> + Send + Sync>;

struct Answer {
    at: Instant,
    found: Arc<OnceCell<Found>>,
    /// `PublicNames::forgotten` when it was asked for.
    forgotten: u64,
}

/// More names than an admin types.
const PUBLIC_NAMES: usize = 64;

/// The names an admin typed that have had a public address since the start (`Resolver::typed`).
#[derive(Default)]
struct PublicNames {
    names: Mutex<Vec<String>>,
    /// Goes up when one is forgotten: answers of before then count no more.
    forgotten: AtomicU64,
}

/// One for the process: what the relays saw counts for the images and the downloads too.
static SEEN_HERE: LazyLock<Arc<PublicNames>> = LazyLock::new(Arc::default);

impl PublicNames {
    /// Whether the name has, or has had, a public address.
    fn note(&self, name: &str, is_public: bool) -> bool {
        let mut names = locked(&self.names);
        let is_known = names.iter().any(|known| known == name);
        if is_public && !is_known {
            if names.len() >= PUBLIC_NAMES {
                names.remove(0);
            }
            names.push(name.to_string());
        }
        is_public || is_known
    }

    fn forget(&self, name: &str) {
        self.forgotten.fetch_add(1, Ordering::AcqRel);
        locked(&self.names).retain(|known| known != name);
    }
}

/// An admin saved this address (a link, or a host name) of a provider or a guide: where it leads is judged anew.
pub fn forget_public_name(address: &str) {
    let host = match address.contains("://") {
        true => Url::parse(address),
        false => Url::parse(&format!("http://{address}")),
    };
    if let Some(host) = host.ok().as_ref().and_then(Url::host_str) {
        SEEN_HERE.forget(&host_key(host));
    }
}

/// The names, looked up at most once in 30 s, and the check of what they lead to. A name that has
/// no address is remembered as long (Node asks again at once), so a dead one costs one lookup.
pub struct Resolver {
    lookup: Lookup,
    answers: Mutex<HashMap<String, Answer>>,
    turns: Arc<Semaphore>,
    /// Provider names last seen with a public address.
    seen_public: Mutex<HashSet<String>>,
    public_names: Arc<PublicNames>,
    lookup_limit: Duration,
    lookup_turn: Duration,
    pub(crate) proxied_limit: Duration,
    /// Names without an address here are left to the proxy.
    pub(crate) proxy_resolves: bool,
}

impl Default for Resolver {
    fn default() -> Self {
        let lookup: Lookup =
            Arc::new(|name| Ok((name, 0u16).to_socket_addrs()?.map(|a| a.ip()).collect()));
        Resolver {
            public_names: SEEN_HERE.clone(),
            ..Resolver::with(lookup)
        }
    }
}

impl Resolver {
    pub(crate) fn with(lookup: Lookup) -> Self {
        Resolver {
            lookup,
            answers: Mutex::default(),
            turns: Arc::new(Semaphore::new(LOOKUPS)),
            seen_public: Mutex::default(),
            public_names: Arc::default(),
            lookup_limit: LOOKUP_LIMIT,
            lookup_turn: LOOKUP_TURN,
            proxied_limit: PROXIED_LOOKUP,
            proxy_resolves: crate::outbound_way::proxy_resolves(),
        }
    }

    /// Every address of a host. A name without one is not asked for again for a while.
    #[cfg(test)]
    async fn addresses_of(&self, host: &str) -> Found {
        self.find(host, true).await
    }

    /// `keeps_failures`: a stream's next try must not fail for a name server that is back.
    async fn find(&self, host: &str, keeps_failures: bool) -> Found {
        let limits = (self.lookup_turn, self.lookup_limit);
        self.find_within(host, keeps_failures, limits).await
    }

    /// `limits`: for the wait for a turn, and for the lookup itself.
    async fn find_within(
        &self,
        host: &str,
        keeps_failures: bool,
        limits: (Duration, Duration),
    ) -> Found {
        let name = host_key(host);
        if let Some(address) = crate::private_address::parse(&name) {
            return Ok(Arc::from([address]));
        }
        let forgotten = self.public_names.forgotten.load(Ordering::Acquire);
        let cell = {
            let mut answers = locked(&self.answers);
            match answers.get(&name) {
                Some(answer) if answer.at.elapsed() < KEEP && answer.forgotten == forgotten => {
                    answer.found.clone()
                }
                _ => {
                    if answers.len() >= KEEP_MAX {
                        let oldest = answers.iter().min_by_key(|(_, a)| a.at);
                        if let Some(oldest) = oldest.map(|(name, _)| name.clone()) {
                            answers.remove(&oldest);
                        }
                    }
                    let found = Arc::new(OnceCell::new());
                    let answer = Answer {
                        at: Instant::now(),
                        found: found.clone(),
                        forgotten,
                    };
                    answers.insert(name.clone(), answer);
                    found
                }
            }
        };
        let found = cell
            .get_or_init(|| self.look_up(name.clone(), limits))
            .await
            .clone();
        // Busy: it was never asked for.
        if found == Err(Failed::Busy) || (found.is_err() && !keeps_failures) {
            let mut answers = locked(&self.answers);
            if answers
                .get(&name)
                .is_some_and(|a| Arc::ptr_eq(&a.found, &cell))
            {
                answers.remove(&name);
            }
        }
        found
    }

    async fn look_up(&self, name: String, (turn, limit): (Duration, Duration)) -> Found {
        let turn = timeout(turn, self.turns.clone().acquire_owned()).await;
        let Ok(Ok(turn)) = turn else {
            return Err(Failed::Busy);
        };
        let (lookup, asked) = (self.lookup.clone(), name.clone());
        let found = tokio::task::spawn_blocking(move || {
            // Held by the thread, which goes on when nobody waits any more.
            let _turn = turn;
            lookup(&asked)
        });
        let mut addresses = match timeout(limit, found).await {
            Ok(Ok(Ok(addresses))) => addresses,
            _ => Vec::new(),
        };
        let mut seen = HashSet::new();
        addresses.retain(|a| seen.insert(*a));
        if addresses.is_empty() {
            // Remembered from now on, not from when it was asked.
            if let Some(answer) = locked(&self.answers).get_mut(&name) {
                answer.at = Instant::now();
            }
            return Err(Failed::Lookup);
        }
        Ok(addresses.into())
    }

    /// The addresses a request to `url` may connect to; `Failed::Refused` when there are none.
    pub async fn allowed(&self, url: &Url, reach: Reach, facts: &Facts) -> Found {
        let (_, host, port) = place_of(url)?;
        let is_relay = matches!(reach, Reach::Relay { .. });
        let found = self.find(&host, !is_relay).await?;
        let home_network = match reach {
            Reach::Trusted => return Ok(found),
            Reach::Public => return only(&found, |a| !is_not_public(a)),
            Reach::Relay { home_network } => home_network,
        };
        if facts.is_provider_host(&host) {
            self.watch_provider(&host, &found);
            return self.typed(&host, &found);
        }
        if facts.is_guide(&host, port) {
            return self.typed(&host, &found);
        }
        if !found.iter().any(|a| is_not_public(*a)) {
            return Ok(found);
        }
        let own = match &facts.provider {
            Some(provider) => {
                let own = self.find(&provider.host, false).await;
                own.and_then(|own| self.typed(&provider.host, &own)).ok()
            }
            None => None,
        };
        let own = own.as_deref().unwrap_or_default();
        let at_home = is_at_home(own);
        let home_allowed = home_network || at_home;
        only(&found, |a| {
            !is_not_public(a) || (at_home && own.contains(&a)) || (home_allowed && is_home(a))
        })
    }

    /// Where a name leads that an admin typed (the provider, the guide): anywhere, but one that has a public address, or
    /// had one since the start (or since an admin saved it), not to this machine. Its name server is somebody else's. Home
    /// addresses stay: at home the same name may have both. A link-local address is nobody's provider.
    fn typed(&self, host: &str, found: &Arc<[IpAddr]>) -> Found {
        let is_near = |a: IpAddr| is_not_public(a) && !is_home(a);
        let is_public = found.iter().any(|a| !is_not_public(*a));
        let was_public = self.public_names.note(&host_key(host), is_public);
        let is_refused = |a: IpAddr| is_link_local(a) || (was_public && is_near(a));
        if found.iter().any(|a| is_refused(*a)) {
            return only(found, |a| !is_refused(a));
        }
        Ok(found.clone())
    }

    /// The same for a request that an outbound proxy sends on. A name without an address here is refused, but for the
    /// provider's own and its guide's, or where the proxy's name server is to decide (`proxy_resolves`): then, and for
    /// `Reach::Trusted`, there is nothing in the list, and the proxy is given the name. More: outbound_way.rs.
    pub async fn allowed_through(&self, url: &Url, reach: Reach, facts: &Facts) -> Found {
        let (_, host, port) = place_of(url)?;
        let home_network = match reach {
            Reach::Trusted => return Ok(Arc::from([])),
            Reach::Public => None,
            Reach::Relay { home_network } => Some(home_network),
        };
        let limits = (self.proxied_limit, self.proxied_limit);
        match self.find_within(&host, true, limits).await {
            Ok(_) => return self.allowed(url, reach, facts).await,
            Err(Failed::Lookup) => {}
            // Too many lookups at once says nothing about the name.
            Err(failed) => return Err(failed),
        }
        if home_network.is_some() && (facts.is_provider_host(&host) || facts.is_guide(&host, port))
        {
            return Ok(Arc::from([]));
        }
        if !self.proxy_resolves {
            return Err(Failed::Lookup);
        }
        match near(&host) {
            Some(Near::ThisMachine) => Err(Failed::Refused { home: false }),
            Some(Near::Home) if home_network != Some(true) => Err(Failed::Refused { home: true }),
            _ => Ok(Arc::from([])),
        }
    }

    /// Whether a proxy is given the name of an http address: there is no address to give it, or its own name server is to
    /// decide (`PORTALCAST_PROXY_RESOLVES=1`).
    pub fn goes_by_name(&self, addresses: &[IpAddr]) -> bool {
        addresses.is_empty() || self.proxy_resolves
    }

    /// Says so, once per change, when a provider's name stops leading to the internet.
    fn watch_provider(&self, host: &str, found: &[IpAddr]) {
        let mut seen = locked(&self.seen_public);
        if !found.iter().any(|a| is_not_public(*a)) {
            seen.insert(host.to_string());
        } else if seen.remove(host) {
            crate::log(serde_json::json!({
                "event": "provider_moved_private",
                "host": host,
                "note": "expected after a network change at home; otherwise check the provider or your name server",
            }));
        }
    }
}

/// Whether a provider with these addresses is at home or on this machine, so that its playlists may lead there under other
/// names. One that has a public IPv4 address as well is on the internet; a public IPv6 one many a machine at home has too.
fn is_at_home(own: &[IpAddr]) -> bool {
    own.iter().any(|a| is_not_public(*a)) && !own.iter().any(|a| is_public_v4(*a))
}

/// The addresses that pass, or a refusal.
fn only(found: &[IpAddr], passes: impl Fn(IpAddr) -> bool) -> Found {
    let allowed: Vec<IpAddr> = found.iter().copied().filter(|a| passes(*a)).collect();
    if allowed.is_empty() {
        return Err(Failed::Refused {
            home: found.iter().any(|a| is_home(*a)),
        });
    }
    Ok(allowed.into())
}

/// HTTPS or not, the host as compared, and the port.
type Key = (bool, String, u16);

fn place_of(url: &Url) -> Result<Key, Failed> {
    let https = match url.scheme() {
        "http" => false,
        "https" => true,
        _ => return Err(Failed::Address("scheme")),
    };
    let host = url.host_str().ok_or(Failed::Address("host"))?;
    let port = url.port_or_known_default().ok_or(Failed::Address("port"))?;
    Ok((https, host_key(host), port))
}

#[derive(Clone, Debug)]
pub struct Limits {
    /// Requests at once, until their answer is read: to one host, and in all.
    pub per_host: usize,
    pub total: usize,
    /// Header names as `User-Agent`, the way Node's client writes them.
    pub title_case: bool,
    /// Connections kept for the next request, per host.
    pub idle_per_host: usize,
    pub idle_for: Duration,
    /// How long a request waits for its turn.
    pub turn: Duration,
    /// Connecting, with TLS.
    pub connect: Duration,
    /// From the request to the answer's headers (`Ask::first_byte` changes it for one request).
    pub first_byte: Duration,
    /// A body that sends nothing for this long is given up.
    pub silent: Duration,
    /// The most one connection buffers (its headers must fit in it).
    pub buffer: usize,
}

impl Limits {
    pub const IMAGES: Limits = Limits {
        per_host: 8,
        total: 64,
        title_case: false,
        idle_per_host: 4,
        idle_for: Duration::from_secs(15),
        turn: Duration::from_secs(12),
        connect: Duration::from_secs(10),
        first_byte: Duration::from_secs(15),
        silent: Duration::from_secs(15),
        buffer: 64 * 1024,
    };
}

struct Connection {
    sender: SendRequest<Body>,
    /// The address that was checked. None: judged by its name alone, behind a proxy.
    peer: Option<IpAddr>,
    /// The proxy that reads the requests itself; None: they go to the site, also through a proxy.
    reader: Option<Arc<Proxy>>,
    /// Dropped with the connection, which closes it whatever hyper is doing.
    _task: Running,
}

struct Running(tokio::task::AbortHandle);

impl Drop for Running {
    fn drop(&mut self) {
        self.0.abort();
    }
}

struct Idle {
    connection: Connection,
    since: Instant,
}

struct Host {
    turns: Arc<Semaphore>,
    /// The last one used is at the end.
    idle: Vec<Idle>,
}

impl Host {
    /// Requests under way, or waiting for their turn, hold the semaphore too.
    fn in_use(&self) -> bool {
        !self.idle.is_empty() || Arc::strong_count(&self.turns) > 1
    }
}

pub struct Upstream {
    pub resolver: Arc<Resolver>,
    limits: Limits,
    by: By,
    ways: Arc<Ways>,
    turns: Arc<Semaphore>,
    hosts: Mutex<HashMap<Key, Host>>,
    sweeping: AtomicBool,
    /// Tests: every connection, whatever address was checked, goes to the stub on this port, as
    /// plain HTTP, and its checked address is noted.
    #[cfg(any(test, feature = "testing"))]
    detour: Option<Detour>,
}

#[cfg(any(test, feature = "testing"))]
pub struct Detour {
    pub port: u16,
    /// Addresses where nobody answers.
    pub dead: Vec<IpAddr>,
    pub connected: Arc<Mutex<Vec<IpAddr>>>,
}

/// One request. A redirect is answered as it is.
pub struct Ask<'a> {
    pub method: Method,
    pub url: &'a Url,
    /// Sent as given, but for the ones about the connection; Host comes from the address.
    pub headers: HeaderMap,
    pub body: Option<Body>,
    pub reach: Reach,
    pub first_byte: Option<Duration>,
}

pub struct Got {
    pub status: StatusCode,
    pub headers: HeaderMap,
    pub body: Reading,
}

/// How a request on one connection went wrong.
enum Lost {
    /// Not sent: the request can go to another connection.
    Unsent(Box<Request<Body>>),
    /// The connection closed under it.
    Closed,
    For(Failed),
}

impl Upstream {
    pub fn new(resolver: Arc<Resolver>, limits: Limits) -> Arc<Self> {
        Self::by_ways(resolver, limits, By::Axios, Ways::here())
    }

    /// For what Node asks for by fetch, which reads the proxy's variables its own way.
    pub fn fetching(resolver: Arc<Resolver>, limits: Limits) -> Arc<Self> {
        Self::by_ways(resolver, limits, By::Fetch, Ways::here())
    }

    pub(crate) fn by_ways(
        resolver: Arc<Resolver>,
        limits: Limits,
        by: By,
        ways: Arc<Ways>,
    ) -> Arc<Self> {
        Arc::new(Upstream {
            resolver,
            by,
            ways,
            turns: Arc::new(Semaphore::new(limits.total)),
            limits,
            hosts: Mutex::default(),
            sweeping: AtomicBool::new(false),
            #[cfg(any(test, feature = "testing"))]
            detour: None,
        })
    }

    /// A client whose names are `names` and whose connections all end at a stub.
    #[cfg(any(test, feature = "testing"))]
    pub fn detoured(
        names: HashMap<String, Vec<IpAddr>>,
        limits: Limits,
        detour: Detour,
    ) -> Arc<Self> {
        let resolver = Resolver::with(Arc::new(move |name| {
            let found = names.get(name).cloned();
            found.ok_or_else(|| std::io::Error::other("no such name"))
        }));
        let mut upstream = Upstream::new(Arc::new(resolver), limits);
        Arc::get_mut(&mut upstream).expect("just made").detour = Some(detour);
        upstream
    }

    fn way(&self, (https, host, port): &Key) -> Option<Arc<Proxy>> {
        self.ways.to(self.by, *https, host, *port)
    }

    /// The addresses a request to `url` may connect to (`Resolver::allowed`, or `allowed_through` where a proxy
    /// sends it on).
    pub async fn allowed(&self, url: &Url, reach: Reach, facts: &Facts) -> Found {
        match self.way(&place_of(url)?) {
            None => self.resolver.allowed(url, reach, facts).await,
            Some(_) => self.resolver.allowed_through(url, reach, facts).await,
        }
    }

    /// Sends one request and gives the answer's headers, with its body still to be read.
    pub async fn open(self: &Arc<Self>, ask: Ask<'_>, facts: &Facts) -> Result<Got, Failed> {
        let (url, reach) = (ask.url, ask.reach);
        let key = place_of(url)?;
        let way = self.way(&key);
        // A kept connection to a public address needs no lookup; a private one is checked again.
        let mut allowed = None;
        if !self.has_ready(&key, reach) {
            allowed = Some(self.allowed(url, reach, facts).await?);
        }
        let mut account = None;
        if has_account(url) {
            // With Node such an address is Node's; one that anybody may name gets no account at all.
            if !is_alone() || matches!(reach, Reach::Public) {
                return Err(Failed::Address("account"));
            }
            account = crate::outbound_way::account_header(url);
        }
        let turn = self.turn(&key).await?;
        let first_byte = ask.first_byte.unwrap_or(self.limits.first_byte);
        let again = ask.body.is_none() && matches!(ask.method, Method::GET | Method::HEAD);
        let mut head = Head::of(&ask, way.is_some() && !key.0)?;
        if let Some(account) = account {
            // What the caller says itself counts, as with axios's `auth`.
            let headers = &mut head.headers;
            headers.entry(header::AUTHORIZATION).or_insert(account);
        }
        let mut sent = ask.body.unwrap_or_else(body::empty);
        // One kept connection at most: when it is dead, those kept beside it probably are too.
        if let Some(kept) = self.take_idle(&key, reach, allowed.as_deref()) {
            let request = head.request(sent, kept.reader.as_deref());
            match exchange(kept, request, first_byte).await {
                Ok((response, connection)) => {
                    let_through(&response, &connection)?;
                    return Ok(self.got(response, connection, key, turn));
                }
                Err(Lost::Unsent(back)) => sent = back.into_body(),
                // It had been closed at the other end meanwhile.
                Err(Lost::Closed) if again => sent = body::empty(),
                Err(Lost::Closed) => return Err(Failed::Closed),
                Err(Lost::For(failed)) => return Err(failed),
            }
        }
        let allowed = match allowed {
            Some(allowed) => allowed,
            None => self.allowed(url, reach, facts).await?,
        };
        let connection = timeout(self.limits.connect, self.connect(&allowed, &key, way))
            .await
            .map_err(|_| Failed::Timeout("connecting"))??;
        let request = head.request(sent, connection.reader.as_deref());
        match exchange(connection, request, first_byte).await {
            Ok((response, connection)) => {
                let_through(&response, &connection)?;
                Ok(self.got(response, connection, key, turn))
            }
            Err(Lost::For(failed)) => Err(failed),
            Err(Lost::Unsent(_) | Lost::Closed) => Err(Failed::Closed),
        }
    }

    fn got(
        self: &Arc<Self>,
        response: hyper::Response<Incoming>,
        connection: Connection,
        key: Key,
        turn: Turn,
    ) -> Got {
        let (parts, incoming) = response.into_parts();
        let mut body = Reading {
            incoming,
            lease: Some(Lease {
                upstream: self.clone(),
                key,
                connection,
                _turn: turn,
            }),
            silent: self.limits.silent,
            alarm: Box::pin(sleep(self.limits.silent)),
            waiting: false,
            back: Bytes::new(),
            hold: None,
        };
        if body.incoming.is_end_stream() {
            body.finish();
        }
        Got {
            status: parts.status,
            headers: parts.headers,
            body,
        }
    }

    async fn turn(&self, key: &Key) -> Result<Turn, Failed> {
        let host = {
            let mut hosts = locked(&self.hosts);
            if hosts.len() >= HOSTS_MAX {
                hosts.retain(|_, h| h.in_use());
            }
            let host = hosts.entry(key.clone()).or_insert_with(|| Host {
                turns: Arc::new(Semaphore::new(self.limits.per_host)),
                idle: Vec::new(),
            });
            host.turns.clone()
        };
        let both = async {
            Some(Turn {
                _host: host.acquire_owned().await.ok()?,
                _total: self.turns.clone().acquire_owned().await.ok()?,
            })
        };
        timeout(self.limits.turn, both)
            .await
            .ok()
            .flatten()
            .ok_or(Failed::Busy)
    }

    /// Whether a kept connection may be used without asking for the host's addresses.
    fn has_ready(&self, key: &Key, reach: Reach) -> bool {
        locked(&self.hosts).get(key).is_some_and(|h| {
            h.idle
                .iter()
                .any(|i| !i.connection.sender.is_closed() && may_use(i, reach, None))
        })
    }

    fn take_idle(&self, key: &Key, reach: Reach, allowed: Option<&[IpAddr]>) -> Option<Connection> {
        let mut hosts = locked(&self.hosts);
        let idle = &mut hosts.get_mut(key)?.idle;
        idle.retain(|i| !i.connection.sender.is_closed());
        let at = idle.iter().rposition(|i| may_use(i, reach, allowed))?;
        Some(idle.remove(at).connection)
    }

    /// Keeps a connection whose answer was read to its end.
    fn keep(self: &Arc<Self>, key: &Key, connection: Connection) {
        if connection.sender.is_closed() || self.limits.idle_per_host == 0 {
            return;
        }
        {
            let mut hosts = locked(&self.hosts);
            let Some(host) = hosts.get_mut(key) else {
                return;
            };
            if host.idle.len() >= self.limits.idle_per_host {
                host.idle.remove(0);
            }
            host.idle.push(Idle {
                connection,
                since: Instant::now(),
            });
        }
        if self.sweeping.swap(true, Ordering::AcqRel) {
            return;
        }
        let me = Arc::downgrade(self);
        let every = self.limits.idle_for / 3;
        tokio::spawn(async move {
            loop {
                sleep(every).await;
                let Some(me) = me.upgrade() else { return };
                if !me.sweep() {
                    return;
                }
            }
        });
    }

    /// Closes what has waited too long; false when nothing waits any more.
    fn sweep(&self) -> bool {
        let mut hosts = locked(&self.hosts);
        for host in hosts.values_mut() {
            host.idle.retain(|i| {
                i.since.elapsed() < self.limits.idle_for && !i.connection.sender.is_closed()
            });
        }
        hosts.retain(|_, h| h.in_use());
        let waiting = hosts.values().any(|h| !h.idle.is_empty());
        if !waiting {
            // Under the lock: a connection kept from now on starts a new sweep.
            self.sweeping.store(false, Ordering::Release);
        }
        waiting
    }

    async fn connect(
        &self,
        addresses: &[IpAddr],
        key: &Key,
        way: Option<Arc<Proxy>>,
    ) -> Result<Connection, Failed> {
        let (https, host, port) = key;
        #[cfg(any(test, feature = "testing"))]
        if let Some(detour) = &self.detour {
            let peer = addresses[0];
            locked(&detour.connected).push(peer);
            if detour.dead.contains(&peer) {
                return Err(Failed::Connect("nobody there".into()));
            }
            let tcp = TcpStream::connect(("127.0.0.1", detour.port)).await;
            let tcp = tcp.map_err(|e| Failed::Connect(e.kind().to_string()))?;
            return self.start(tcp, Some(peer), None).await;
        }
        if let Some(proxy) = way {
            if !https && self.resolver.goes_by_name(addresses) {
                let peer = addresses.first().copied();
                let wire = proxy.open(None).await?;
                return self.start(wire, peer, Some(proxy)).await;
            }
            let (wire, peer) = proxy.open_to(host, addresses, *port, *https).await?;
            if !https {
                return self.start(wire, peer, None).await;
            }
            return self.start(secured(host, wire).await?, peer, None).await;
        }
        let (tcp, peer) = first_to_answer(addresses, *port).await?;
        let _ = tcp.set_nodelay(true);
        if !https {
            return self.start(tcp, Some(peer), None).await;
        }
        self.start(secured(host, tcp).await?, Some(peer), None)
            .await
    }

    async fn start<T>(
        &self,
        stream: T,
        peer: Option<IpAddr>,
        reader: Option<Arc<Proxy>>,
    ) -> Result<Connection, Failed>
    where
        T: AsyncRead + AsyncWrite + Unpin + Send + 'static,
    {
        let mut builder = Builder::new();
        builder.max_buf_size(self.limits.buffer.max(8192));
        builder.title_case_headers(self.limits.title_case);
        let (sender, connection) = builder
            .handshake(TokioIo::new(stream))
            .await
            .map_err(|_| Failed::Closed)?;
        let task = tokio::spawn(async move {
            let _ = connection.await;
        });
        Ok(Connection {
            sender,
            peer,
            reader,
            _task: Running(task.abort_handle()),
        })
    }
}

/// The same connection, encrypted, its certificate checked against `host` (as `host_key` gives it).
pub async fn secured<T>(host: &str, stream: T) -> Result<tokio_rustls::client::TlsStream<T>, Failed>
where
    T: AsyncRead + AsyncWrite + Unpin,
{
    let config = crate::http_out::tls_config().ok_or(Failed::Tls("no root certificates"))?;
    let name = rustls::pki_types::ServerName::try_from(host.to_string());
    let name = name.map_err(|_| Failed::Tls("name"))?;
    let connector = tokio_rustls::TlsConnector::from(config);
    let secured = connector.connect(name, stream).await;
    secured.map_err(|e| handshake_failed(&e))
}

/// Err: the answer is not the site's but its proxy's, which read the request and wants a sign-in.
fn let_through(
    response: &hyper::Response<Incoming>,
    connection: &Connection,
) -> Result<(), Failed> {
    if connection.reader.is_some() && response.status() == StatusCode::PROXY_AUTHENTICATION_REQUIRED
    {
        return Err(crate::outbound_way::refused(407));
    }
    Ok(())
}

/// Why there is no TLS connection: only what rustls itself refuses is about TLS. A reset or an early
/// end is a network's, or a busy provider's.
fn handshake_failed(error: &std::io::Error) -> Failed {
    let inner = error.get_ref();
    match inner.and_then(|e| e.downcast_ref::<rustls::Error>()) {
        Some(rustls::Error::InvalidCertificate(_)) => Failed::Tls("certificate"),
        Some(_) => Failed::Tls("handshake"),
        None if error.kind() == std::io::ErrorKind::UnexpectedEof => Failed::Closed,
        None => Failed::Connect(error.kind().to_string()),
    }
}

/// A kept connection's address, judged for this request: a public one passes every rule. One without an address was
/// judged by its name, and that must still be all there is to judge it by.
fn may_use(idle: &Idle, reach: Reach, allowed: Option<&[IpAddr]>) -> bool {
    reach == Reach::Trusted
        || match idle.connection.peer {
            Some(peer) => {
                !is_not_public(peer) || allowed.is_some_and(|allowed| allowed.contains(&peer))
            }
            None => allowed.is_some_and(<[IpAddr]>::is_empty),
        }
}

/// A request's permits, given back when its answer was read or dropped.
struct Turn {
    _host: OwnedSemaphorePermit,
    _total: OwnedSemaphorePermit,
}

/// A request without its body, so that it can be sent again.
struct Head {
    method: Method,
    target: Uri,
    /// The whole address, for a proxy that reads the request.
    whole: Option<Uri>,
    headers: HeaderMap,
}

impl Head {
    /// `may_be_read`: by a proxy, which has to be told the whole address.
    fn of(ask: &Ask<'_>, may_be_read: bool) -> Result<Head, Failed> {
        let url = ask.url;
        let path = match url.query() {
            Some(query) => format!("{}?{query}", url.path()),
            None => url.path().to_string(),
        };
        let host = match (url.host_str(), url.port()) {
            (Some(host), Some(port)) => format!("{host}:{port}"),
            (Some(host), None) => host.to_string(),
            (None, _) => return Err(Failed::Address("host")),
        };
        let whole: Option<Uri> = if may_be_read {
            // The name as it was judged.
            let (_, name, port) = place_of(url)?;
            let whole = format!("{}{path}", crate::outbound_way::origin(&name, port));
            Some(whole.parse().map_err(|_| Failed::Address("path"))?)
        } else {
            None
        };
        let host = HeaderValue::from_str(&host).map_err(|_| Failed::Address("host"))?;
        let mut headers = HeaderMap::with_capacity(ask.headers.len() + 1);
        headers.insert(header::HOST, host);
        for (name, value) in &ask.headers {
            let about_connection = [
                header::HOST,
                header::CONNECTION,
                header::TE,
                header::TRAILER,
                header::TRANSFER_ENCODING,
                header::UPGRADE,
                header::EXPECT,
                header::PROXY_AUTHORIZATION,
            ]
            .contains(name)
                || matches!(name.as_str(), "keep-alive" | "proxy-connection");
            if !about_connection {
                headers.append(name.clone(), value.clone());
            }
        }
        Ok(Head {
            method: ask.method.clone(),
            whole,
            target: path.parse().map_err(|_| Failed::Address("path"))?,
            headers,
        })
    }

    /// `reader`: the proxy that reads the request; it is told the whole address, and who asks.
    fn request(&self, body: Body, reader: Option<&Proxy>) -> Request<Body> {
        let mut request = Request::new(body);
        *request.method_mut() = self.method.clone();
        *request.uri_mut() = self.target.clone();
        *request.headers_mut() = self.headers.clone();
        if let (Some(proxy), Some(whole)) = (reader, &self.whole) {
            *request.uri_mut() = whole.clone();
            if let Some(account) = proxy.authorization() {
                let headers = request.headers_mut();
                headers.insert(header::PROXY_AUTHORIZATION, account.clone());
            }
        }
        request
    }
}

/// One request on one connection, up to the answer's headers.
async fn exchange(
    mut connection: Connection,
    request: Request<Body>,
    first_byte: Duration,
) -> Result<(hyper::Response<Incoming>, Connection), Lost> {
    // A kept connection is ready a moment after its last answer ended.
    match timeout(Duration::from_secs(1), connection.sender.ready()).await {
        Ok(Ok(())) => {}
        _ => return Err(Lost::Unsent(Box::new(request))),
    }
    let answer = connection.sender.try_send_request(request);
    match timeout(first_byte, answer).await {
        Err(_) => Err(Lost::For(Failed::Timeout("first byte"))),
        Ok(Ok(response)) => Ok((response, connection)),
        Ok(Err(mut error)) => Err(match error.take_message() {
            Some(request) => Lost::Unsent(Box::new(request)),
            None if error.error().is_parse() => Lost::For(Failed::Http),
            None => Lost::Closed,
        }),
    }
}

/// The families in turn, starting with the first address's, as Node's net tries them.
fn in_turns(addresses: &[IpAddr]) -> Vec<IpAddr> {
    let first_is_v4 = addresses.first().is_some_and(IpAddr::is_ipv4);
    let (first, second): (Vec<IpAddr>, Vec<IpAddr>) = addresses
        .iter()
        .copied()
        .partition(|a| a.is_ipv4() == first_is_v4);
    let mut out = Vec::with_capacity(addresses.len());
    let (mut first, mut second) = (first.into_iter(), second.into_iter());
    loop {
        let pair = (first.next(), second.next());
        if pair == (None, None) {
            return out;
        }
        out.extend(pair.0.into_iter().chain(pair.1));
    }
}

/// Tries every address, a new one each 250 ms or as soon as one fails; the first connection wins
/// and the other tries end.
pub async fn first_to_answer(
    addresses: &[IpAddr],
    port: u16,
) -> Result<(TcpStream, IpAddr), Failed> {
    let mut left = in_turns(addresses).into_iter();
    let mut tries = JoinSet::new();
    let mut why = String::from("no address");
    loop {
        if let Some(address) = left.next() {
            tries.spawn(async move { (address, TcpStream::connect((address, port)).await) });
        } else if tries.is_empty() {
            return Err(Failed::Connect(why));
        }
        let ended = if left.len() > 0 {
            match timeout(HEAD_START, tries.join_next()).await {
                Ok(ended) => ended,
                Err(_) => continue,
            }
        } else {
            tries.join_next().await
        };
        match ended {
            Some(Ok((address, Ok(tcp)))) => return Ok((tcp, address)),
            Some(Ok((_, Err(error)))) => why = error.kind().to_string(),
            Some(Err(_)) | None => {}
        }
    }
}

/// What an answer being read holds.
struct Lease {
    upstream: Arc<Upstream>,
    key: Key,
    connection: Connection,
    _turn: Turn,
}

/// An answer's body, as it arrives. Its connection is kept when it is read to the end, and closed
/// when it is dropped before. Its errors are `Failed`.
pub struct Reading {
    incoming: Incoming,
    lease: Option<Lease>,
    silent: Duration,
    alarm: Pin<Box<Sleep>>,
    /// The alarm is set: the last look found nothing to read.
    waiting: bool,
    /// Read before, and given again before the rest.
    back: Bytes,
    /// Dropped when that is gone.
    hold: Option<Box<dyn Send + Sync>>,
}

/// What was put back goes out in parts of this size, so that a viewer who leaves in the middle is noticed.
const BACK: usize = 256 * 1024;

impl Reading {
    /// Bytes that were read, for the next one who reads.
    pub fn put_back(&mut self, mut bytes: Vec<u8>) {
        bytes.shrink_to_fit();
        self.back = bytes.into();
    }

    /// Keeps what counts the bytes put back for as long as they are here.
    pub fn hold(&mut self, count: impl Send + Sync + 'static) {
        self.hold = Some(Box::new(count));
    }

    /// What was put back and is not read again yet.
    pub fn back(&self) -> &[u8] {
        &self.back
    }

    fn finish(&mut self) {
        if let Some(lease) = self.lease.take() {
            lease.upstream.keep(&lease.key, lease.connection);
        }
    }
}

impl hyper::body::Body for Reading {
    type Data = Bytes;
    type Error = BoxError;

    fn poll_frame(
        self: Pin<&mut Self>,
        cx: &mut Context<'_>,
    ) -> Poll<Option<Result<Frame<Bytes>, BoxError>>> {
        let me = self.get_mut();
        if !me.back.is_empty() {
            let part = me.back.split_to(me.back.len().min(BACK));
            return Poll::Ready(Some(Ok(Frame::data(part))));
        }
        me.hold = None;
        match Pin::new(&mut me.incoming).poll_frame(cx) {
            Poll::Ready(Some(Ok(frame))) => {
                me.waiting = false;
                if me.incoming.is_end_stream() {
                    me.finish();
                }
                Poll::Ready(Some(Ok(frame)))
            }
            Poll::Ready(None) => {
                me.finish();
                Poll::Ready(None)
            }
            Poll::Ready(Some(Err(_))) => {
                me.lease = None;
                Poll::Ready(Some(Err(Box::new(Failed::Closed))))
            }
            Poll::Pending => {
                if !me.waiting {
                    me.waiting = true;
                    me.alarm.as_mut().reset(Instant::now() + me.silent);
                }
                match me.alarm.as_mut().poll(cx) {
                    Poll::Pending => Poll::Pending,
                    Poll::Ready(()) => {
                        me.lease = None;
                        Poll::Ready(Some(Err(Box::new(Failed::Timeout("silent body")))))
                    }
                }
            }
        }
    }

    fn is_end_stream(&self) -> bool {
        self.back.is_empty() && self.incoming.is_end_stream()
    }

    fn size_hint(&self) -> SizeHint {
        let (rest, back) = (self.incoming.size_hint(), self.back.len() as u64);
        let mut hint = SizeHint::new();
        if let Some(upper) = rest.upper() {
            hint.set_upper(upper + back);
        }
        hint.set_lower(rest.lower() + back);
        hint
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::testing::{names, recorded_images as recorded};
    use http_body_util::{BodyExt, Full};
    use tokio::io::{AsyncReadExt, AsyncWriteExt};
    use tokio::net::TcpListener;
    use tokio::sync::mpsc::{UnboundedReceiver, unbounded_channel};

    /// upstreamGuard.ts allowedAddresses, for every provider and host recorded.
    #[tokio::test]
    async fn hosts_are_allowed_as_node_allows_them() {
        let all = recorded();
        let names = names(&all);
        let mut asked = 0;
        for set in all["hosts"].as_array().unwrap() {
            let facts = Facts::from_json(&set["facts"]).unwrap();
            let reach = Reach::Relay {
                home_network: set["homeStreams"].as_bool().unwrap(),
            };
            let names = names.clone();
            let resolver = Resolver::with(Arc::new(move |name| {
                let found = names.get(name).cloned();
                found.ok_or_else(|| std::io::Error::other("no such name"))
            }));
            for answer in set["answers"].as_array().unwrap() {
                let (host, port) = (answer[0].as_str().unwrap(), &answer[1]);
                let url = Url::parse(&format!("http://{host}:{port}/")).unwrap();
                let got = match resolver.allowed(&url, reach, &facts).await {
                    Ok(list) => {
                        Value::from(list.iter().map(ToString::to_string).collect::<Vec<_>>())
                    }
                    Err(Failed::Refused { home: true }) => Value::from("refused, home"),
                    Err(Failed::Refused { home: false }) => Value::from("refused"),
                    Err(_) => Value::from("unknown"),
                };
                assert_eq!(got, answer[2], "{} {answer}", set["name"]);
                asked += 1;
            }
        }
        assert!(asked >= 280, "{asked} hosts");
    }

    /// The provider's own name and the guide's (`typed`), whatever their name server says later.
    #[tokio::test]
    async fn a_name_that_was_public_never_leads_to_this_machine() {
        let answers = Arc::new(Mutex::new(HashMap::<String, Vec<IpAddr>>::new()));
        let given = answers.clone();
        let resolver = Resolver::with(Arc::new(move |name| {
            let found = locked(&given).get(name).cloned();
            found.ok_or_else(|| std::io::Error::other("no such name"))
        }));
        let facts = |provider: &str| {
            Facts::from_json(&serde_json::json!({
                "base": format!("http://{provider}:80"),
                "provider": { "host": provider, "port": 80 },
                "guide": { "host": "guide.example", "port": 80 },
                "direct": true, "slot": 1,
            }))
            .unwrap()
        };
        let ask = async |provider: &str, host: &str, found: &[&str], home_network: bool| {
            let found = found.iter().map(|a| a.parse().unwrap()).collect();
            locked(&answers).insert(host.into(), found);
            // As after its 30 s.
            locked(&resolver.answers).clear();
            let url = Url::parse(&format!("http://{host}/")).unwrap();
            let reach = Reach::Relay { home_network };
            let said = resolver.allowed(&url, reach, &facts(provider)).await;
            said.map(|list| list.iter().map(ToString::to_string).collect::<Vec<_>>())
        };
        let refused = Err(Failed::Refused { home: false });
        for name in ["tv.example", "guide.example"] {
            // On this machine from the start: that is where it is.
            let own = ask("tv.example", name, &["127.0.0.1"], true).await;
            assert_eq!(own.unwrap(), ["127.0.0.1"], "{name}");
            let mixed = ["93.184.216.34", "127.0.0.1", "fe80::1", "192.168.1.5"];
            let both = ask("tv.example", name, &mixed, true).await;
            assert_eq!(both.unwrap(), ["93.184.216.34", "192.168.1.5"], "{name}");
            for near in ["127.0.0.1", "::1", "169.254.169.254", "0.0.0.0"] {
                let later = ask("tv.example", name, &[near], true).await;
                assert_eq!(later, refused, "{name}, {near}");
            }
            // Split DNS, and a server that moves home.
            let home = ask("tv.example", name, &["192.168.1.5"], true).await;
            assert_eq!(home.unwrap(), ["192.168.1.5"], "{name}");
        }
        // An address of this machine in a public provider's answer opens the home network to nobody.
        ask(
            "two.example",
            "two.example",
            &["93.184.216.34", "127.0.0.1"],
            false,
        )
        .await
        .unwrap();
        let other = ask("two.example", "lan.example", &["192.168.1.6"], false).await;
        assert_eq!(other, Err(Failed::Refused { home: true }));
    }

    #[test]
    fn a_provider_with_a_public_ipv4_address_is_not_at_home() {
        for (own, is) in [
            ("192.168.1.5", true),
            ("127.0.0.1", true),
            ("192.168.1.5 2606:4700::5", true),
            ("93.184.216.34 10.0.0.2", false),
            ("::ffff:93.184.216.34 10.0.0.2", false),
            ("64:ff9b::5db8:d822 10.0.0.2", false),
            ("2002:5db8:d822::1 10.0.0.2", false),
            ("::ffff:192.168.1.5", true),
            ("93.184.216.34", false),
            ("2606:4700::5", false),
            ("", false),
        ] {
            let list = own.split_whitespace().map(|a| a.parse().unwrap());
            assert_eq!(is_at_home(&list.collect::<Vec<IpAddr>>()), is, "{own}");
        }
    }

    /// From the first lookup on, whatever is known of the name. A provider at home stays reachable, also by a name, and so
    /// does one on this machine.
    #[tokio::test]
    async fn a_link_local_address_is_nobodys_provider() {
        let names: HashMap<String, Vec<IpAddr>> = [
            ("meta.example", "169.254.169.254"),
            ("mapped.example", "::ffff:169.254.169.254"),
            ("nas.lan", "fe80::5 192.168.1.5"),
            ("proxy.lan", "127.0.0.1"),
            ("two.example", "93.184.216.34 10.0.0.2"),
            ("tuner.lan", "192.168.1.6"),
        ]
        .into_iter()
        .map(|(name, found)| {
            let found = found.split_whitespace().map(|a| a.parse().unwrap());
            (name.to_string(), found.collect())
        })
        .collect();
        let resolver = Resolver::with(Arc::new(move |name| {
            let found = names.get(name).cloned();
            found.ok_or_else(|| std::io::Error::other("no such name"))
        }));
        let place = |host: &str| {
            Some(Place {
                host: host.into(),
                port: 80,
            })
        };
        let ask = async |facts: &Facts, host: &str| {
            let url = Url::parse(&format!("http://{host}/")).unwrap();
            let reach = Reach::Relay {
                home_network: false,
            };
            let said = resolver.allowed(&url, reach, facts).await;
            said.map(|list| list.iter().map(ToString::to_string).collect::<Vec<_>>())
        };
        for (host, want) in [
            ("meta.example", None),
            ("mapped.example", None),
            ("169.254.169.254", None),
            ("nas.lan", Some("192.168.1.5")),
            ("192.168.1.5", Some("192.168.1.5")),
            ("proxy.lan", Some("127.0.0.1")),
            ("127.0.0.1", Some("127.0.0.1")),
        ] {
            let provider = Facts {
                provider: place(host),
                ..Facts::default()
            };
            let guide = Facts {
                guide: place(host),
                ..Facts::default()
            };
            for facts in [provider, guide] {
                match (ask(&facts, host).await, want) {
                    (Ok(got), Some(want)) => assert_eq!(got, [want], "{host}"),
                    (got, _) => assert_eq!(got, Err(Failed::Refused { home: false }), "{host}"),
                }
            }
        }
        // Another host at home: with a provider there, not with one on the internet that names a home address too.
        for (provider, host, is_allowed) in [
            ("nas.lan", "tuner.lan", true),
            ("nas.lan", "192.168.1.5", true),
            ("proxy.lan", "127.0.0.1", true),
            ("two.example", "tuner.lan", false),
            ("two.example", "10.0.0.2", false),
        ] {
            let facts = Facts {
                provider: place(provider),
                ..Facts::default()
            };
            let got = ask(&facts, host).await;
            assert_eq!(got.is_ok(), is_allowed, "{provider}, {host}");
        }
    }

    /// What one part of the program saw counts for all, until an admin saves the address.
    #[tokio::test]
    async fn a_public_name_is_known_to_all_until_it_is_saved() {
        let near = Arc::new(AtomicBool::new(false));
        let make = |names: &Arc<PublicNames>| {
            let near = near.clone();
            Resolver {
                public_names: names.clone(),
                ..Resolver::with(Arc::new(move |_| {
                    let is_near = near.load(Ordering::Acquire);
                    let address = if is_near {
                        "127.0.0.1"
                    } else {
                        "93.184.216.34"
                    };
                    Ok(vec![address.parse().unwrap()])
                }))
            }
        };
        let names = Arc::default();
        let (relay, images) = (make(&names), make(&names));
        let facts = Facts {
            provider: Some(Place {
                host: "tv.example".into(),
                port: 80,
            }),
            ..Facts::default()
        };
        let url = Url::parse("http://tv.example/").unwrap();
        let reach = Reach::Relay {
            home_network: false,
        };
        assert!(relay.allowed(&url, reach, &facts).await.is_ok());
        near.store(true, Ordering::Release);
        let refused = Err(Failed::Refused { home: false });
        assert_eq!(images.allowed(&url, reach, &facts).await, refused);
        // The answer that `relay` still keeps is one of before.
        names.forget("tv.example");
        for resolver in [&relay, &images] {
            let found = resolver.allowed(&url, reach, &facts).await.unwrap();
            assert_eq!(found[0].to_string(), "127.0.0.1");
        }
        for n in 0..200 {
            names.note(&format!("{n}.example"), true);
        }
        assert_eq!(locked(&names.names).len(), PUBLIC_NAMES);
    }

    /// A name server that hangs: a name's own time starts at its turn, one without a turn is `Busy`
    /// and not remembered, and a name without an answer is asked for once.
    #[tokio::test]
    async fn lookups_take_turns() {
        let asked = Arc::new(Mutex::new(Vec::new()));
        let noted = asked.clone();
        let mut resolver = Resolver::with(Arc::new(move |name| {
            locked(&noted).push(name.to_string());
            if name.starts_with("slow") {
                std::thread::sleep(Duration::from_millis(600));
            }
            Err(std::io::Error::other("no such name"))
        }));
        resolver.lookup_limit = Duration::from_millis(100);
        resolver.lookup_turn = Duration::from_millis(100);
        let resolver = Arc::new(resolver);
        let mut asks = JoinSet::new();
        for i in 0..LOOKUPS {
            let resolver = resolver.clone();
            asks.spawn(async move { resolver.addresses_of(&format!("slow{i}.invalid")).await });
        }
        while let Some(found) = asks.join_next().await {
            assert_eq!(found.unwrap(), Err(Failed::Lookup));
        }
        // Their threads still hold every place.
        let found = resolver.addresses_of("next.invalid").await;
        assert_eq!(found, Err(Failed::Busy));
        sleep(Duration::from_millis(700)).await;
        for _ in 0..3 {
            let found = resolver.addresses_of("next.invalid").await;
            assert_eq!(found, Err(Failed::Lookup));
        }
        let asked = locked(&asked);
        assert_eq!(asked.iter().filter(|n| *n == "next.invalid").count(), 1);
        assert_eq!(asked.len(), LOOKUPS + 1);
    }

    /// A name server that is away for a moment: a stream's next try asks it again.
    #[tokio::test]
    async fn a_failed_lookup_is_not_kept_for_streams() {
        let asked = Arc::new(Mutex::new(0));
        let noted = asked.clone();
        let resolver = Resolver::with(Arc::new(move |_| {
            let mut asked = locked(&noted);
            *asked += 1;
            if *asked < 3 {
                return Err(std::io::Error::other("away"));
            }
            Ok(vec!["203.0.113.10".parse().unwrap()])
        }));
        let url = Url::parse("http://cdn.invalid/a").unwrap();
        let facts = Facts::default();
        let relay = Reach::Relay {
            home_network: false,
        };
        for wanted in [false, false, true, true] {
            let found = resolver.allowed(&url, relay, &facts).await;
            assert_eq!(found.is_ok(), wanted);
        }
        // An address found is kept.
        assert_eq!(*locked(&asked), 3);
    }

    #[test]
    fn only_what_tls_refuses_is_a_tls_failure() {
        use std::io::{Error, ErrorKind};
        let refused = rustls::Error::HandshakeNotComplete;
        let certificate =
            rustls::Error::InvalidCertificate(rustls::CertificateError::UnknownIssuer);
        for (error, wanted) in [
            (
                Error::new(ErrorKind::InvalidData, refused),
                Failed::Tls("handshake"),
            ),
            (
                Error::new(ErrorKind::InvalidData, certificate),
                Failed::Tls("certificate"),
            ),
            (
                Error::new(ErrorKind::UnexpectedEof, "tls handshake eof"),
                Failed::Closed,
            ),
            (
                Error::from(ErrorKind::ConnectionReset),
                Failed::Connect(ErrorKind::ConnectionReset.to_string()),
            ),
        ] {
            assert_eq!(handshake_failed(&error), wanted);
        }
    }

    #[test]
    fn a_proxy_or_other_certificates_leave_the_install_to_node() {
        let with = |name: &'static str, value: &'static str| {
            direct_in(move |asked| (asked == name).then(|| value.to_string()))
        };
        assert!(direct_in(|_| None));
        assert!(with("HTTP_PROXY", ""));
        assert!(with("NODE_TLS_REJECT_UNAUTHORIZED", "1"));
        for name in [
            "HTTP_PROXY",
            "https_proxy",
            "ALL_PROXY",
            "NODE_USE_ENV_PROXY",
        ] {
            assert!(!with(name, "http://10.0.0.1:3128"), "{name}");
        }
        assert!(!with("NODE_TLS_REJECT_UNAUTHORIZED", "0"));
        assert!(!with("NODE_EXTRA_CA_CERTS", "/ca.pem"));
    }

    #[test]
    fn both_families_take_turns() {
        let list =
            |texts: &[&str]| -> Vec<IpAddr> { texts.iter().map(|t| t.parse().unwrap()).collect() };
        assert_eq!(
            in_turns(&list(&["1.1.1.1", "1.0.0.1", "2606::1", "1.1.1.2"])),
            list(&["1.1.1.1", "2606::1", "1.0.0.1", "1.1.1.2"])
        );
        assert_eq!(in_turns(&[]), Vec::<IpAddr>::new());
    }

    /// A server that gives every request `answer`: its port, how many connections it had, and a
    /// message for each that ended.
    async fn stub(
        answer: &'static [u8],
        close: bool,
    ) -> (u16, Arc<Mutex<usize>>, UnboundedReceiver<()>) {
        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let port = listener.local_addr().unwrap().port();
        let count = Arc::new(Mutex::new(0));
        let (ended, ends) = unbounded_channel();
        let counted = count.clone();
        tokio::spawn(async move {
            while let Ok((mut tcp, _)) = listener.accept().await {
                *locked(&counted) += 1;
                let ended = ended.clone();
                tokio::spawn(async move {
                    let mut got = Vec::new();
                    while let Ok(1..) = tcp.read_buf(&mut got).await {
                        if got.ends_with(b"\r\n\r\n") {
                            got.clear();
                            if tcp.write_all(answer).await.is_err() || close {
                                break;
                            }
                        }
                    }
                    drop(tcp);
                    let _ = ended.send(());
                });
            }
        });
        (port, count, ends)
    }

    fn client(port: u16, limits: Limits) -> Arc<Upstream> {
        let ip = |text: &str| vec![text.parse().unwrap()];
        let names = HashMap::from([
            ("cdn.invalid".to_string(), ip("203.0.113.10")),
            ("lan.invalid".to_string(), ip("192.168.1.9")),
        ]);
        let detour = Detour {
            port,
            dead: Vec::new(),
            connected: Arc::default(),
        };
        Upstream::detoured(names, limits, detour)
    }

    fn get(url: &Url, reach: Reach) -> Ask<'_> {
        Ask {
            method: Method::GET,
            url,
            headers: HeaderMap::new(),
            body: None,
            reach,
            first_byte: None,
        }
    }

    const FIVE: &[u8] = b"HTTP/1.1 200 OK\r\ncontent-length: 5\r\n\r\nhello";

    #[tokio::test]
    async fn a_connection_is_kept_and_checked_again() {
        let (port, count, _ends) = stub(FIVE, false).await;
        let upstream = client(port, Limits::IMAGES);
        let facts = Facts::default();
        let url = Url::parse("http://lan.invalid/a").unwrap();
        let home = Reach::Relay { home_network: true };
        for _ in 0..4 {
            let got = upstream.open(get(&url, home), &facts).await.unwrap();
            assert_eq!(got.body.collect().await.unwrap().to_bytes(), "hello");
        }
        assert_eq!(*locked(&count), 1);
        // The setting went off: the kept connection is not used, nor a new one made.
        let off = Reach::Relay {
            home_network: false,
        };
        for reach in [off, Reach::Public] {
            let refused = upstream.open(get(&url, reach), &facts).await.err();
            assert_eq!(refused, Some(Failed::Refused { home: true }));
        }
        assert_eq!(*locked(&count), 1);
    }

    #[tokio::test]
    async fn a_connection_closed_at_the_other_end_is_replaced() {
        let (port, count, mut ends) = stub(FIVE, true).await;
        let upstream = client(port, Limits::IMAGES);
        let url = Url::parse("http://cdn.invalid/a").unwrap();
        for _ in 0..3 {
            let ask = get(&url, Reach::Public);
            let got = upstream.open(ask, &Facts::default()).await.unwrap();
            assert_eq!(got.body.collect().await.unwrap().to_bytes(), "hello");
            ends.recv().await.unwrap();
        }
        assert_eq!(*locked(&count), 3);
    }

    /// Every connection answers once and closes at its second request: of two kept ones only one is
    /// tried, then a new one.
    #[tokio::test]
    async fn one_dead_connection_is_enough() {
        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let port = listener.local_addr().unwrap().port();
        let requests = Arc::new(Mutex::new(Vec::new()));
        let noted = requests.clone();
        tokio::spawn(async move {
            for connection in 1..100 {
                let (mut tcp, _) = listener.accept().await.unwrap();
                let noted = noted.clone();
                tokio::spawn(async move {
                    for request in 1..=2 {
                        let mut got = Vec::new();
                        while !got.ends_with(b"\r\n\r\n") {
                            match tcp.read_buf(&mut got).await {
                                Ok(1..) => {}
                                _ => return,
                            }
                        }
                        locked(&noted).push(connection);
                        if request == 1 {
                            tcp.write_all(FIVE).await.unwrap();
                        }
                    }
                });
            }
        });
        let upstream = client(port, Limits::IMAGES);
        let url = Url::parse("http://cdn.invalid/a").unwrap();
        let facts = Facts::default();
        let ask = || get(&url, Reach::Public);
        let first = upstream.open(ask(), &facts).await.unwrap();
        let second = upstream.open(ask(), &facts).await.unwrap();
        for got in [first, second] {
            assert_eq!(got.body.collect().await.unwrap().to_bytes(), "hello");
        }
        let third = upstream.open(ask(), &facts).await.unwrap();
        assert_eq!(third.body.collect().await.unwrap().to_bytes(), "hello");
        let requests = locked(&requests).clone();
        assert_eq!(requests, [1, 2, 2, 3]);
    }

    #[tokio::test]
    async fn a_dropped_body_closes_its_connection_and_frees_its_turn() {
        let long = b"HTTP/1.1 200 OK\r\ncontent-length: 500000\r\n\r\nhello";
        let (port, count, mut ends) = stub(long, false).await;
        let limits = Limits {
            per_host: 1,
            turn: Duration::from_millis(100),
            ..Limits::IMAGES
        };
        let upstream = client(port, limits);
        let url = Url::parse("http://cdn.invalid/a").unwrap();
        let facts = Facts::default();
        let ask = || get(&url, Reach::Public);
        let mut got = upstream.open(ask(), &facts).await.unwrap();
        got.body.frame().await.unwrap().unwrap();
        // Its turn is taken while it is read.
        let busy = upstream.open(ask(), &facts).await.err();
        assert_eq!(busy, Some(Failed::Busy));
        drop(got);
        timeout(Duration::from_secs(5), ends.recv())
            .await
            .expect("the other end sees it close");
        assert!(upstream.open(ask(), &facts).await.is_ok());
        assert_eq!(*locked(&count), 2);
    }

    #[tokio::test]
    async fn silence_has_an_end() {
        let limits = Limits {
            silent: Duration::from_millis(50),
            first_byte: Duration::from_millis(500),
            ..Limits::IMAGES
        };
        let url = Url::parse("http://cdn.invalid/a").unwrap();
        let facts = Facts::default();
        let half = b"HTTP/1.1 200 OK\r\ncontent-length: 9\r\n\r\nhello";
        let (port, _, _ends) = stub(half, false).await;
        let upstream = client(port, limits.clone());
        let ask = get(&url, Reach::Public);
        let got = upstream.open(ask, &facts).await.unwrap();
        let error = got.body.collect().await.err().unwrap();
        assert_eq!(
            error.downcast_ref::<Failed>(),
            Some(&Failed::Timeout("silent body"))
        );
        let (port, _, _ends) = stub(b"", false).await;
        let upstream = client(port, limits);
        let nothing = upstream.open(get(&url, Reach::Public), &facts).await.err();
        assert_eq!(nothing, Some(Failed::Timeout("first byte")));
    }

    /// A body goes up as it is made, and the headers about the connection are ours.
    #[tokio::test]
    async fn uploads_and_headers() {
        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let port = listener.local_addr().unwrap().port();
        let server = tokio::spawn(async move {
            let (mut tcp, _) = listener.accept().await.unwrap();
            let mut got = Vec::new();
            while !got.ends_with(b"the body") {
                assert!(tcp.read_buf(&mut got).await.unwrap() > 0);
            }
            tcp.write_all(b"HTTP/1.1 204 No Content\r\n\r\n")
                .await
                .unwrap();
            String::from_utf8(got).unwrap()
        });
        let upstream = client(port, Limits::IMAGES);
        let url = Url::parse("http://cdn.invalid:8080/a%20b?c=d").unwrap();
        let mut ask = get(&url, Reach::Public);
        ask.method = Method::POST;
        for (name, value) in [
            ("range", "bytes=0-1"),
            ("connection", "upgrade"),
            ("host", "other.invalid"),
        ] {
            ask.headers.insert(name, HeaderValue::from_static(value));
        }
        ask.body = Some(
            Full::new(Bytes::from_static(b"the body"))
                .map_err(|never| match never {})
                .boxed_unsync(),
        );
        let got = upstream.open(ask, &Facts::default()).await.unwrap();
        assert_eq!(got.status, StatusCode::NO_CONTENT);
        let sent = server.await.unwrap();
        assert!(sent.starts_with("POST /a%20b?c=d HTTP/1.1\r\nhost: cdn.invalid:8080\r\n"));
        assert!(sent.contains("range: bytes=0-1\r\n"));
        assert!(!sent.contains("upgrade") && !sent.contains("other.invalid"));
    }
}
