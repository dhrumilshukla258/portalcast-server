//! One request to a provider and its answer: what stalker.ts gets from axios (streaming/httpClient.ts),
//! which rust/tests/cases/provider-wire.json records from real sockets.
//!
//! - **Off unless told** (`Power`): with `Off` nothing is sent. A portal account is one device: as long
//!   as Node holds the session, nobody else may ask.
//! - Addresses go through upstream.rs, as Node's through upstreamGuard.ts: the provider's own host
//!   anywhere, another (a redirect) by the relays' rule.
//! - The time limit is for silence, as in Node: a long answer that keeps coming is not cut.
//! - One request is one request: trying again is provider_stalker.rs's. Only a kept connection that the
//!   portal had closed meanwhile is replaced at once (upstream.rs); Node waits a second there.
//! - `Trouble` never holds an address, a command or a token: it may be logged.
//!
//! Unlike Node, on the wire: `Accept-Encoding` leaves out `br`, which only Node unpacks; no `Connection`
//! header (HTTP/1.1 keeps the connection without it); header names in another case; `'` in a query is
//! sent as `%27`. A connection reset inside a body is not tried again (Node tells it from a closed one).

#![allow(dead_code)] // wired by the lead

use crate::provider_pace::{KnobsNow, Later};
use crate::upstream::{Ask, Facts, Failed, Got, Limits, Reach, Upstream};
use http_body_util::BodyExt;
use hyper::Method;
use hyper::header::{self, HeaderMap, HeaderName, HeaderValue};
use std::io::Read;
use std::sync::Arc;
use std::time::Duration;
use tokio::time::timeout;
use url::Url;

/// follow-redirects' own limit, which axios leaves as it is.
const MAX_REDIRECTS: usize = 21;
/// Node has no limit here; the largest channel lists are some 20 MB.
const MAX_BODY: usize = 256 << 20;
const MAX_UNPACKED: u64 = 1 << 30;
/// Node leaves connecting to the system, which gives up after about two minutes on Linux.
const CONNECT: Duration = Duration::from_secs(130);

impl Limits {
    /// For a portal: how many at once is the client's to say (provider_pace.rs), not this pool's.
    pub const PROVIDER: Limits = Limits {
        per_host: 32,
        total: 64,
        title_case: true,
        idle_per_host: 5,
        idle_for: Duration::from_secs(30),
        turn: Duration::from_secs(600),
        connect: CONNECT,
        // Both are the setting's: `Ask::first_byte`, and the reading below.
        first_byte: Duration::from_secs(600),
        silent: Duration::from_secs(660),
        buffer: 256 * 1024,
    };
}

/// A parameter as axios writes it; what is undefined or null is left out of the address.
#[derive(Clone, PartialEq, Eq)]
pub enum Param {
    Undefined,
    Null,
    Text(String),
}

impl Param {
    /// As in a key of what is kept: `${value}`.
    pub fn as_key(&self) -> &str {
        match self {
            Param::Undefined => "undefined",
            Param::Null => "null",
            Param::Text(text) => text,
        }
    }
}

impl From<&str> for Param {
    fn from(text: &str) -> Self {
        Param::Text(text.to_string())
    }
}

impl From<String> for Param {
    fn from(text: String) -> Self {
        Param::Text(text)
    }
}

impl From<&Option<String>> for Param {
    fn from(text: &Option<String>) -> Self {
        text.as_deref().map_or(Param::Undefined, Param::from)
    }
}

/// axios's query: encodeURIComponent, but `:`, `$` and `,` stay and a space is `+`.
pub fn query(params: &[(&str, Param)]) -> String {
    let mut out = String::new();
    for (name, value) in params {
        let Param::Text(value) = value else { continue };
        if !out.is_empty() {
            out.push('&');
        }
        push_encoded(name, &mut out);
        out.push('=');
        push_encoded(value, &mut out);
    }
    out
}

fn push_encoded(text: &str, out: &mut String) {
    const HEX: &[u8; 16] = b"0123456789ABCDEF";
    for b in text.bytes() {
        match b {
            b'A'..=b'Z' | b'a'..=b'z' | b'0'..=b'9' => out.push(char::from(b)),
            b'-' | b'_' | b'.' | b'!' | b'~' | b'*' | b'\'' | b'(' | b')' => {
                out.push(char::from(b));
            }
            b':' | b'$' | b',' => out.push(char::from(b)),
            b' ' => out.push('+'),
            _ => {
                out.push('%');
                out.push(char::from(HEX[usize::from(b >> 4)]));
                out.push(char::from(HEX[usize::from(b & 15)]));
            }
        }
    }
}

/// A header's value as axios sends it (sanitizeHeaderValue.js): no control characters, nor a space at
/// either end. `Bearer ` without a token is `Bearer`.
pub fn header_text(value: &str) -> String {
    let mut text = value.to_string();
    text.retain(|c| c == '\t' || !c.is_ascii_control());
    text.trim_matches([' ', '\t']).to_string()
}

/// As Node writes it: one byte for each character up to U+00FF; it refuses others.
fn header_value(text: &str) -> Option<HeaderValue> {
    let bytes = text.chars().map(|c| u8::try_from(u32::from(c)).ok());
    HeaderValue::from_bytes(&bytes.collect::<Option<Vec<u8>>>()?).ok()
}

/// A request for a provider. It holds the account: no Debug.
#[derive(Clone)]
pub struct WireAsk {
    pub url: String,
    /// Each value as `header_text` gives it.
    pub headers: Vec<(HeaderName, String)>,
    pub timeout_ms: u64,
    /// The provider it is for: its own host may be at home.
    pub facts: Arc<Facts>,
}

/// An answer, whatever its status.
#[derive(Clone)]
pub struct Reply {
    pub status: u16,
    pub retry_after: Option<String>,
    /// The body as provider_json.rs reads it.
    pub data: Arc<str>,
}

/// There was no whole answer.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Broken {
    /// Node's word for it.
    pub code: &'static str,
    /// The answer's status, when it had begun.
    pub status: Option<u16>,
    /// Node's client sends the request again after this.
    pub is_retried: bool,
    /// The provider was not reached (providerDown.ts).
    pub is_down: bool,
}

impl Broken {
    pub(crate) const fn new(code: &'static str, is_retried: bool, is_down: bool) -> Self {
        Broken {
            code,
            status: None,
            is_retried,
            is_down,
        }
    }

    fn in_answer(self, status: u16) -> Self {
        Broken {
            status: Some(status),
            is_retried: false,
            ..self
        }
    }
}

pub(crate) const TOO_SLOW: Broken = Broken::new("ECONNABORTED", false, true);
pub(crate) const CUT: Broken = Broken::new("ERR_BAD_RESPONSE", false, false);

fn broken(failed: Failed) -> Broken {
    match failed {
        Failed::Refused { .. } => Broken::new("ERR_ADDRESS_REFUSED", false, false),
        Failed::Lookup => Broken::new("ENOTFOUND", true, true),
        Failed::Busy => Broken::new("EAI_AGAIN", true, true),
        Failed::Timeout("connecting") => Broken::new("ETIMEDOUT", false, true),
        Failed::Timeout(_) => TOO_SLOW,
        Failed::Connect(why) => match why.as_str() {
            "timed out" => Broken::new("ETIMEDOUT", false, true),
            "connection reset" => Broken::new("ECONNRESET", true, true),
            "host unreachable" => Broken::new("EHOSTUNREACH", true, true),
            "network unreachable" => Broken::new("ENETUNREACH", true, true),
            _ => Broken::new("ECONNREFUSED", true, true),
        },
        Failed::Address(_) => Broken::new("ERR_INVALID_URL", false, false),
        Failed::Tls(_) => Broken::new("ERR_TLS", true, false),
        Failed::Http => Broken::new("HPE_INVALID_CONSTANT", true, false),
        Failed::Closed => Broken::new("ECONNRESET", true, true),
    }
}

/// Why the client has no answer to give. Never holds an address, a command or a token.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Trouble {
    /// The breaker is open: not asked.
    Open,
    Broken(Broken),
    /// Another status than 200 and 429.
    Status(u16),
    /// 429, after the retries there are.
    RateLimited {
        retry_after: Option<String>,
    },
    /// The portal refused the session twice.
    Unauthorized,
    /// There is no session to ask with.
    SignIn(&'static str),
    /// The profile was switched: nothing more goes to the old portal.
    Switched,
}

impl Trouble {
    /// providerDown.ts isProviderDown.
    pub fn is_down(&self) -> bool {
        match self {
            Trouble::Open => true,
            Trouble::Broken(broken) => broken.is_down,
            _ => false,
        }
    }

    /// The HTTP status Node's error carries (`err.response.status`): it has none for a plain 500.
    pub fn status(&self) -> Option<u16> {
        match self {
            Trouble::Broken(broken) => broken.status,
            Trouble::RateLimited { .. } => Some(429),
            _ => None,
        }
    }

    pub(crate) fn is_refusal(&self) -> bool {
        matches!(self, Trouble::Status(401 | 403))
    }
}

pub trait Wire: Send + Sync {
    fn send(&self, ask: WireAsk) -> Later<Result<Reply, Broken>>;
}

/// Whether requests may leave.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum Power {
    #[default]
    Off,
    /// Node asks this provider nothing any more.
    On,
}

/// The wire to real providers.
#[derive(Clone)]
pub struct HttpWire {
    upstream: Arc<Upstream>,
    knobs: KnobsNow,
    power: Power,
}

impl HttpWire {
    /// `upstream` is made with `Limits::PROVIDER`.
    pub fn new(upstream: Arc<Upstream>, knobs: KnobsNow, power: Power) -> Self {
        HttpWire {
            upstream,
            knobs,
            power,
        }
    }

    async fn exchange(self, ask: WireAsk) -> Result<Reply, Broken> {
        let limit = Duration::from_millis(ask.timeout_ms);
        let mut url = Url::parse(&ask.url).map_err(|_| broken(Failed::Address("text")))?;
        let mut headers = HeaderMap::with_capacity(ask.headers.len());
        for (name, value) in &ask.headers {
            let value = header_value(value);
            let value = value.ok_or(Broken::new("ERR_INVALID_CHAR", false, false))?;
            headers.insert(name.clone(), value);
        }
        let reach = Reach::Relay {
            home_network: (self.knobs)().home_network_streams,
        };
        for _ in 0..=MAX_REDIRECTS {
            let request = Ask {
                method: Method::GET,
                url: &url,
                headers: headers.clone(),
                body: None,
                reach,
                first_byte: Some(limit),
            };
            let got = self.upstream.open(request, &ask.facts).await;
            let got = got.map_err(broken)?;
            let Some(next) = next_address(&got, &url)? else {
                return read(got, limit).await;
            };
            if leaves(&url, &next) {
                headers.remove(header::AUTHORIZATION);
                headers.remove(header::COOKIE);
            }
            url = next;
        }
        Err(Broken::new("ERR_FR_TOO_MANY_REDIRECTS", true, false))
    }
}

impl Wire for HttpWire {
    fn send(&self, ask: WireAsk) -> Later<Result<Reply, Broken>> {
        if self.power == Power::Off {
            return Box::pin(async { Err(Broken::new("ERR_SWITCHED_OFF", false, false)) });
        }
        Box::pin(self.clone().exchange(ask))
    }
}

/// Where a redirect leads; None: it is the answer.
fn next_address(got: &Got, from: &Url) -> Result<Option<Url>, Broken> {
    if !got.status.is_redirection() {
        return Ok(None);
    }
    let Some(location) = got.headers.get(header::LOCATION) else {
        return Ok(None);
    };
    let location = String::from_utf8_lossy(location.as_bytes());
    if location.is_empty() {
        return Ok(None);
    }
    let next = from.join(&location);
    next.map(Some)
        .map_err(|_| Broken::new("ERR_INVALID_URL", true, false))
}

/// follow-redirects: the session's headers stay behind when the address goes to another host that is not
/// below this one, or to a less safe scheme.
fn leaves(from: &Url, to: &Url) -> bool {
    let host = |url: &Url| {
        let name = url.host_str().unwrap_or_default();
        match url.port() {
            Some(port) => format!("{name}:{port}"),
            None => name.to_string(),
        }
    };
    let (old, new) = (host(from), host(to));
    let is_below = new
        .strip_suffix(old.as_str())
        .is_some_and(|name| name.len() > 1 && name.ends_with('.'));
    (to.scheme() != from.scheme() && to.scheme() != "https") || (old != new && !is_below)
}

async fn read(got: Got, limit: Duration) -> Result<Reply, Broken> {
    let status = got.status.as_u16();
    let text_of = |name: HeaderName| {
        let value = got.headers.get(name)?.to_str().ok()?;
        Some(value.to_string())
    };
    let retry_after = text_of(header::RETRY_AFTER);
    let coding = text_of(header::CONTENT_ENCODING)
        .unwrap_or_default()
        .to_lowercase();
    let mut body = got.body;
    let mut bytes = Vec::new();
    loop {
        // What Node's client says of a silent body is that the answer was cut.
        let Ok(frame) = timeout(limit, body.frame()).await else {
            return Err(CUT.in_answer(status));
        };
        match frame {
            None => break,
            Some(Ok(frame)) => {
                if let Ok(data) = frame.into_data() {
                    if bytes.len() + data.len() > MAX_BODY {
                        return Err(CUT.in_answer(status));
                    }
                    bytes.extend_from_slice(&data);
                }
            }
            Some(Err(_)) if is_packed(&coding) => {
                return Err(Broken::new("ECONNRESET", false, true).in_answer(status));
            }
            Some(Err(_)) => return Err(CUT.in_answer(status)),
        }
    }
    // A list of 20 MB takes a while: not on a thread that serves requests.
    let data = tokio::task::spawn_blocking(move || {
        let bytes = unpacked(bytes, &coding)?;
        crate::provider_json::read_body(&bytes)
            .map_err(|_| Broken::new("ERR_ODD_JSON", false, false))
    })
    .await
    .unwrap_or(Err(CUT))
    .map_err(|broken| broken.in_answer(status))?;
    Ok(Reply {
        status,
        retry_after,
        data,
    })
}

fn is_packed(coding: &str) -> bool {
    matches!(
        coding,
        "gzip" | "x-gzip" | "compress" | "x-compress" | "deflate"
    )
}

/// The body unpacked as axios does: by what it begins with, and what is there of one cut short.
fn unpacked(bytes: Vec<u8>, coding: &str) -> Result<Vec<u8>, Broken> {
    if coding == "br" || coding == "zstd" {
        return Err(Broken::new("ERR_CODING", false, false));
    }
    if !is_packed(coding) || bytes.is_empty() {
        return Ok(bytes);
    }
    let packed = &bytes[..];
    let reader: Box<dyn Read + '_> = if packed.starts_with(&[0x1f, 0x8b]) {
        Box::new(flate2::read::MultiGzDecoder::new(packed))
    } else if coding == "deflate" && packed[0] != 0x78 {
        Box::new(flate2::read::DeflateDecoder::new(packed))
    } else {
        Box::new(flate2::read::ZlibDecoder::new(packed))
    };
    let mut out = Vec::new();
    match reader.take(MAX_UNPACKED).read_to_end(&mut out) {
        Err(error) if error.kind() != std::io::ErrorKind::UnexpectedEof => {
            Err(Broken::new("Z_DATA_ERROR", false, false))
        }
        _ => Ok(out),
    }
}

#[cfg(test)]
#[path = "provider_wire_tests.rs"]
mod tests;
