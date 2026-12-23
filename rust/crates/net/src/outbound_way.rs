//! Which way a connection out of the server goes: direct, or through the outbound proxy that the environment names
//! (`HTTP_PROXY`, `HTTPS_PROXY`, `ALL_PROXY`, `NO_PROXY`, each in small letters too). Only without Node
//! (`PORTALCAST_ALONE=1`): with it, what such an install asks of others stays Node's (`upstream::environment_is_direct`).
//!
//! Node asks others by two clients that read these variables in their own ways, so each caller says which of the two its
//! requests were (`By`). Mail goes by neither: its server is always connected to directly.
//!
//! - The proxy opens the connection (`CONNECT`); for https the certificate is checked from end to end.
//! - An http address that goes by name (below): the proxy is given the whole address and asks for it itself.
//! - The proxy's own address may be http or https, with a user name and a password in it. Those go to the proxy only, and
//!   never into a log or an error.
//!
//! **Where a request may lead, with a proxy between** (`Resolver::allowed_through`): the name is looked up and its addresses are
//! checked here, as without a proxy.
//!
//! - The proxy is asked to connect to an address that was checked (`open_to`), for https and for http. The name is only in
//!   what is said inside that connection, so it does not matter where it leads for the proxy. One that opens no
//!   connections for http has to be told so by the next point; the error says it.
//! - A name that has no address here is refused, but for the provider's own host and its guide's, which the proxy is given
//!   by name. `PORTALCAST_PROXY_RESOLVES=1` leaves all such names to the proxy, but for those that say themselves that they
//!   are at home or this machine (`near`), and gives it every http address by name, as Node does. Its name server counts
//!   then: what it says other than ours is not noticed, and what the proxy may reach is for its own rules to say.
//! - What this server's own settings name (`Reach::Trusted`, http_out.rs) is not looked up.

use crate::upstream::{Failed, host_key};
use hyper::header::HeaderValue;
use std::net::IpAddr;
use std::sync::{Arc, LazyLock};
use std::time::Duration;
use tokio::io::{AsyncRead, AsyncReadExt, AsyncWrite, AsyncWriteExt};
use tokio::net::TcpStream;
use url::{Host, Url};

/// All that says how others are reached, for a program started from here.
pub const VARIABLES: [&str; 13] = [
    "PORTALCAST_ALONE",
    PROXY_RESOLVES,
    "HTTP_PROXY",
    "HTTPS_PROXY",
    "ALL_PROXY",
    "NO_PROXY",
    "http_proxy",
    "https_proxy",
    "all_proxy",
    "no_proxy",
    USE_ENV_PROXY,
    EXTRA_CERTIFICATES,
    REJECT_UNAUTHORIZED,
];
const PROXY_RESOLVES: &str = "PORTALCAST_PROXY_RESOLVES";
const USE_ENV_PROXY: &str = "NODE_USE_ENV_PROXY";
pub const EXTRA_CERTIFICATES: &str = "NODE_EXTRA_CA_CERTS";
const REJECT_UNAUTHORIZED: &str = "NODE_TLS_REJECT_UNAUTHORIZED";

/// Reaching the proxy and its answer to CONNECT. Most callers have a shorter time of their own.
const WITHIN: Duration = Duration::from_secs(30);
/// Addresses of one host that are tried.
const TRIES: usize = 3;
/// The most a proxy's answer to CONNECT may be.
const ANSWER_MAX: usize = 16 * 1024;

/// A connection, whatever is under it.
pub trait Wire: AsyncRead + AsyncWrite + Unpin + Send {}
impl<T: AsyncRead + AsyncWrite + Unpin + Send> Wire for T {}

/// The client Node asks with, whose reading of the environment counts.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum By {
    /// axios: always follows the variables.
    Axios,
    /// fetch: only with `NODE_USE_ENV_PROXY=1`, and without `ALL_PROXY`. Jellyfin, the playlist of an M3U profile and
    /// the provider's images are asked for by it.
    Fetch,
}

/// No Debug: it holds the password.
pub struct Proxy {
    host: String,
    port: u16,
    is_https: bool,
    authorization: Option<HeaderValue>,
}

impl Proxy {
    /// `name`: the variable, for what is wrong with it. It is said without the value.
    fn read(name: &str, value: &str, scheme: &str) -> Result<Proxy, String> {
        let wrong = || {
            format!("{name} is not the address of a proxy (http://host:port or https://host:port)")
        };
        // As axios: without a scheme it has that of what is asked for.
        let address = if value.contains("://") {
            value.to_string()
        } else {
            format!("{scheme}://{value}")
        };
        let url = Url::parse(&address).map_err(|_| wrong())?;
        let is_https = match url.scheme() {
            "http" => false,
            "https" => true,
            _ => return Err(wrong()),
        };
        let host = url.host_str().map(host_key).ok_or_else(wrong)?;
        let port = url.port_or_known_default().ok_or_else(wrong)?;
        let authorization = if url.username().is_empty() {
            None
        } else {
            Some(account_header(&url).ok_or_else(wrong)?)
        };
        Ok(Proxy {
            host,
            port,
            is_https,
            authorization,
        })
    }

    /// For a request to an http address, which the proxy reads itself.
    pub fn authorization(&self) -> Option<&HeaderValue> {
        self.authorization.as_ref()
    }

    /// A connection that the proxy has opened to one of these addresses, and which; without any, to the name.
    pub async fn open_to(
        &self,
        name: &str,
        addresses: &[IpAddr],
        port: u16,
        is_https: bool,
    ) -> Result<(Box<dyn Wire>, Option<IpAddr>), Failed> {
        if addresses.is_empty() {
            return Ok((self.open(Some((name, port))).await?, None));
        }
        // IPv4 first: many a proxy has nothing else.
        let mut addresses = addresses.to_vec();
        addresses.sort_by_key(IpAddr::is_ipv6);
        let mut why = Failed::Lookup;
        for address in addresses.into_iter().take(TRIES) {
            let address_text = address.to_string();
            match self.open_for(Some((&address_text, port)), is_https).await {
                Ok(wire) => return Ok((wire, Some(address))),
                Err(failed) => why = failed,
            }
        }
        Err(why)
    }

    /// A connection to the proxy. `target`: one that it has opened to there.
    pub async fn open(&self, target: Option<(&str, u16)>) -> Result<Box<dyn Wire>, Failed> {
        self.open_for(target, true).await
    }

    async fn open_for(
        &self,
        target: Option<(&str, u16)>,
        is_https: bool,
    ) -> Result<Box<dyn Wire>, Failed> {
        let opened = async {
            let tcp = TcpStream::connect((self.host.as_str(), self.port)).await;
            let tcp =
                tcp.map_err(|e| Failed::Proxy(format!("no connection to it: {}", e.kind())))?;
            let _ = tcp.set_nodelay(true);
            let mut wire: Box<dyn Wire> = if self.is_https {
                let tls = crate::upstream::secured(&self.host, tcp).await;
                Box::new(tls.map_err(|e| Failed::Proxy(e.to_string()))?)
            } else {
                Box::new(tcp)
            };
            if let Some((host, port)) = target {
                self.connect(&mut wire, host, port, is_https).await?;
            }
            Ok(wire)
        };
        let opened = tokio::time::timeout(WITHIN, opened).await;
        opened.map_err(|_| Failed::Proxy("no answer in time".into()))?
    }

    async fn connect(
        &self,
        wire: &mut Box<dyn Wire>,
        host: &str,
        port: u16,
        is_https: bool,
    ) -> Result<(), Failed> {
        let broke =
            |e: std::io::Error| Failed::Proxy(format!("the connection broke: {}", e.kind()));
        let host = if host.contains(':') {
            format!("[{host}]")
        } else {
            host.to_string()
        };
        let mut head =
            format!("CONNECT {host}:{port} HTTP/1.1\r\nHost: {host}:{port}\r\n").into_bytes();
        if let Some(authorization) = &self.authorization {
            head.extend_from_slice(b"Proxy-Authorization: ");
            head.extend_from_slice(authorization.as_bytes());
            head.extend_from_slice(b"\r\n");
        }
        head.extend_from_slice(b"\r\n");
        wire.write_all(&head).await.map_err(broke)?;
        wire.flush().await.map_err(broke)?;
        let mut answer = Vec::new();
        let end = loop {
            let mut piece = [0_u8; 1024];
            let n = wire.read(&mut piece).await.map_err(broke)?;
            if n == 0 {
                return Err(Failed::Proxy("it ended the connection".into()));
            }
            answer.extend_from_slice(&piece[..n]);
            if let Some(at) = answer.windows(4).position(|four| four == b"\r\n\r\n") {
                break at + 4;
            }
            if answer.len() > ANSWER_MAX {
                return Err(Failed::Proxy("its answer is not one of a proxy".into()));
            }
        };
        match status_of(&answer) {
            Some(200..=299) if end == answer.len() => Ok(()),
            // Nobody has asked the other side anything yet: what came along is not from there.
            Some(200..=299) | None => Err(Failed::Proxy("its answer is not one of a proxy".into())),
            // Not a site that is away (502 to 504), nor a missing sign-in.
            Some(status @ (400..=406 | 408..=499 | 501)) if !is_https => {
                Err(refused_for_http(status, port))
            }
            Some(status) => Err(refused(status)),
        }
    }
}

/// `http://host:port` for a proxy to read; `host` as `host_key` gives it.
pub fn origin(host: &str, port: u16) -> String {
    let host = if host.contains(':') {
        format!("[{host}]")
    } else {
        host.to_string()
    };
    match port {
        80 => format!("http://{host}"),
        port => format!("http://{host}:{port}"),
    }
}

fn status_of(answer: &[u8]) -> Option<u16> {
    if !answer.starts_with(b"HTTP/1.") || answer.get(8) != Some(&b' ') {
        return None;
    }
    let digits = answer.get(9..12)?;
    std::str::from_utf8(digits).ok()?.parse().ok()
}

/// What a proxy says that does not let a request through.
pub fn refused(status: u16) -> Failed {
    Failed::Proxy(match status {
        407 => "it wants another user name and password than its address has (status 407)".into(),
        status => format!("it refused the connection (status {status})"),
    })
}

/// Some proxies open connections to port 443 only.
fn refused_for_http(status: u16, port: u16) -> Failed {
    Failed::Proxy(format!(
        "it opens no connection to port {port} (status {status}). PORTALCAST_PROXY_RESOLVES=1 gives it http addresses by name instead"
    ))
}

/// The name and password in an address, as a request says them. None: they are no header.
pub fn account_header(url: &Url) -> Option<HeaderValue> {
    let mut account = percent_decoded(url.username());
    account.push(b':');
    account.extend(percent_decoded(url.password().unwrap_or_default()));
    let text = format!("Basic {}", portalcast_base::crypto::base64(&account));
    let mut value = HeaderValue::from_str(&text).ok()?;
    value.set_sensitive(true);
    Some(value)
}

/// decodeURIComponent, but for what is no code, which stays as it is.
fn percent_decoded(text: &str) -> Vec<u8> {
    let bytes = text.as_bytes();
    let mut out = Vec::with_capacity(bytes.len());
    let mut at = 0;
    while at < bytes.len() {
        let digit = |i: usize| {
            let digit = bytes.get(i).and_then(|b| char::from(*b).to_digit(16))?;
            u8::try_from(digit).ok()
        };
        match (bytes[at], digit(at + 1), digit(at + 2)) {
            (b'%', Some(high), Some(low)) => {
                out.push(high * 16 + low);
                at += 3;
            }
            (byte, ..) => {
                out.push(byte);
                at += 1;
            }
        }
    }
    out
}

/// One entry of `NO_PROXY`.
#[derive(Debug, PartialEq)]
enum Exception {
    /// `*`.
    All,
    /// `10.0.0.0/8`: the first address, and how many bits count.
    Network(IpAddr, u32),
    /// `10.0.0.1-10.0.0.9`.
    Span(IpAddr, IpAddr),
    /// A name or an address, `.example.org`, `*.example.org`; only at this port, if one is given.
    Name(String, Option<u16>),
}

/// An address as compared: an IPv4 one written as IPv6 is that IPv4 one.
fn address_of(text: &str) -> Option<IpAddr> {
    let inner = text.strip_prefix('[').and_then(|t| t.strip_suffix(']'));
    let address: IpAddr = inner.unwrap_or(text).parse().ok()?;
    Some(address.to_canonical())
}

fn bits_of(address: IpAddr) -> (u128, u32) {
    match address {
        IpAddr::V4(four) => (u128::from(u32::from(four)), 32),
        IpAddr::V6(six) => (u128::from(six), 128),
    }
}

impl Exception {
    /// None: an entry that means nothing.
    fn read(entry: &str) -> Option<Exception> {
        if entry == "*" {
            return Some(Exception::All);
        }
        if let Some((base, bits)) = entry.split_once('/') {
            let mut bits: u32 = bits.parse().ok()?;
            let address = address_of(base)?;
            if address.is_ipv4() && base.contains(':') {
                bits = bits.checked_sub(96)?;
            }
            return (bits <= bits_of(address).1).then_some(Exception::Network(address, bits));
        }
        if let Some((from, to)) = entry.split_once('-')
            && let (Some(from), Some(to)) = (address_of(from), address_of(to))
        {
            return (from.is_ipv4() == to.is_ipv4()).then_some(Exception::Span(from, to));
        }
        let (name, port) = match entry.rsplit_once(':') {
            Some((name, port))
                if (name.ends_with(']') || !name.contains(':'))
                    && !port.is_empty()
                    && port.bytes().all(|b| b.is_ascii_digit()) =>
            {
                (name, Some(port.parse().ok()?))
            }
            _ => (entry, None),
        };
        let name = name.trim_end_matches('.');
        if name.is_empty() {
            return None;
        }
        // An address may be written short (`127.1`).
        let name = match (address_of(name), Host::parse(name)) {
            (Some(address), _) => address.to_string(),
            (None, Ok(Host::Ipv4(four))) if name.contains('.') => four.to_string(),
            _ => name.to_string(),
        };
        Some(Exception::Name(name, port.filter(|port| *port != 0)))
    }

    /// `host`: as `host_key` gives it, an address as `address_of`.
    fn covers(&self, by: By, host: &str, address: Option<IpAddr>, port: u16) -> bool {
        match self {
            Exception::All => true,
            Exception::Network(base, bits) => address.is_some_and(|address| {
                let ((base, all), (address, same)) = (bits_of(*base), bits_of(address));
                // No bit counts: every address of the family.
                all == same && (*bits == 0 || (base ^ address) >> (all - bits) == 0)
            }),
            Exception::Span(from, to) => address.is_some_and(|address| {
                address.is_ipv4() == from.is_ipv4() && *from <= address && address <= *to
            }),
            Exception::Name(_, Some(only)) if *only != port => false,
            Exception::Name(name, _) => {
                let name = name.as_str();
                if let Some(end) = name.strip_prefix('*') {
                    return host.ends_with(end);
                }
                if let Some(bare) = name.strip_prefix('.') {
                    // fetch takes the name itself with it.
                    return host.ends_with(name) || (by == By::Fetch && host == bare);
                }
                let is_below = || {
                    let rest = host.strip_suffix(name);
                    rest.is_some_and(|rest| rest.ends_with('.'))
                };
                host == name
                    || (by == By::Fetch && is_below())
                    || (is_this_machine(host) && is_this_machine(name))
            }
        }
    }
}

fn is_this_machine(host: &str) -> bool {
    host == "localhost"
        || address_of(host).is_some_and(|address| address.is_loopback() || address.is_unspecified())
}

/// The proxies for http and for https addresses.
type Pair = [Option<Arc<Proxy>>; 2];

/// Everything the environment says about it. The default: always direct.
#[derive(Default)]
pub struct Ways {
    axios: Pair,
    fetch: Pair,
    exceptions: Vec<Exception>,
}

fn environment(name: &str) -> Option<String> {
    std::env::var_os(name).map(|value| value.to_string_lossy().into_owned())
}

/// Whether a name without an address here is left to the proxy's name server.
pub fn proxy_resolves() -> bool {
    environment(PROXY_RESOLVES).as_deref() == Some("1")
}

impl Ways {
    /// This server's.
    pub fn here() -> Arc<Ways> {
        static HERE: LazyLock<Arc<Ways>> = LazyLock::new(|| {
            // One that cannot be read ended the start (`at_start`).
            let read = crate::env_file::is_alone().then(|| Ways::read(environment));
            Arc::new(read.and_then(Result::ok).unwrap_or_default())
        });
        HERE.clone()
    }

    fn read(get: impl Fn(&str) -> Option<String>) -> Result<Ways, String> {
        let set = |name: &str| {
            let value = |name: &str| get(name).filter(|value| !value.is_empty());
            value(&name.to_ascii_lowercase()).or_else(|| value(name))
        };
        let proxy = |name: &str, scheme: &str| {
            let proxy = set(name).map(|value| Proxy::read(name, &value, scheme).map(Arc::new));
            proxy.transpose()
        };
        let http = proxy("HTTP_PROXY", "http")?;
        let https = proxy("HTTPS_PROXY", "https")?;
        let fetch = if get(USE_ENV_PROXY).as_deref() == Some("1") {
            [http.clone(), https.clone().or_else(|| http.clone())]
        } else {
            Pair::default()
        };
        // Each with the scheme of what is asked for, if it has none.
        let (all_http, all_https) = (proxy("ALL_PROXY", "http")?, proxy("ALL_PROXY", "https")?);
        let exceptions = set("NO_PROXY").unwrap_or_default().to_lowercase();
        let entries = exceptions.split(|c: char| c == ',' || c.is_whitespace());
        Ok(Ways {
            axios: [http.or(all_http), https.or(all_https)],
            fetch,
            exceptions: entries.filter_map(Exception::read).collect(),
        })
    }

    /// Whether anything goes through a proxy.
    pub fn is_any(&self) -> bool {
        self.axios.iter().chain(&self.fetch).any(Option::is_some)
    }

    /// The proxy a request to this place goes through; None: straight there.
    pub fn to(&self, by: By, is_https: bool, host: &str, port: u16) -> Option<Arc<Proxy>> {
        let pair = match by {
            By::Axios => &self.axios,
            By::Fetch => &self.fetch,
        };
        let proxy = pair[usize::from(is_https)].as_ref()?;
        let key = host_key(host);
        let address = address_of(&key);
        let key = address.map_or(key, |address| address.to_string());
        let mut exceptions = self.exceptions.iter();
        let is_direct = exceptions.any(|e| e.covers(by, &key, address, port));
        (!is_direct).then(|| proxy.clone())
    }
}

/// Before anything starts, without Node. Err: what is wrong with the variables. Else a line in the log for what they do.
pub fn at_start() -> Result<(), String> {
    let ways = Ways::read(environment)?;
    if ways.is_any() {
        crate::log(serde_json::json!({
            "event": "outbound_proxy",
            "http": ways.axios[0].is_some(),
            "https": ways.axios[1].is_some(),
            "jellyfin_and_playlists": ways.fetch.iter().any(Option::is_some),
            "exceptions": ways.exceptions.len(),
            "proxy_resolves": proxy_resolves(),
        }));
    }
    if environment(REJECT_UNAUTHORIZED).as_deref() == Some("0") {
        crate::log(serde_json::json!({
            "event": "certificates_are_checked",
            "note": "NODE_TLS_REJECT_UNAUTHORIZED=0 is not supported: certificates are still checked. NODE_EXTRA_CA_CERTS names a file with certificates to trust",
        }));
    }
    Ok(())
}

/// Where a name leads that has no address here, when the proxy is to resolve it.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Near {
    ThisMachine,
    Home,
}

/// Ends of names that no public name server knows.
const HOME_ENDS: [&str; 10] = [
    ".local",
    ".lan",
    ".home",
    ".home.arpa",
    ".internal",
    ".intranet",
    ".localdomain",
    ".private",
    ".corp",
    ".domain",
];

/// As far as a name says it itself. None: nothing says that it is not on the internet.
pub fn near(name: &str) -> Option<Near> {
    let is_here = matches!(
        name,
        "localhost" | "localhost.localdomain" | "ip6-localhost" | "ip6-loopback"
    );
    if is_here || name.ends_with(".localhost") {
        return Some(Near::ThisMachine);
    }
    let is_home = !name.contains('.') || HOME_ENDS.iter().any(|end| name.ends_with(end));
    is_home.then_some(Near::Home)
}

#[cfg(test)]
#[path = "outbound_way_tests.rs"]
mod tests;
