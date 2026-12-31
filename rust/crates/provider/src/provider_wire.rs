//! One request to a provider and its answer: what stalker.ts gets from axios (streaming/httpClient.ts),
//! which rust/tests/cases/provider-wire.json records from real sockets.
//!
//! - **Off unless told** (`Power`): with `Off` nothing is sent. A portal account is one device: as long
//!   as Node holds the session, nobody else may ask.
//! - **The head of a request is Node's, byte for byte** (provider_http.rs): the headers in their order
//!   and spelling, `Connection: keep-alive` and `br` among them.
//! - Addresses go through upstream.rs's check, as Node's through upstreamGuard.ts: the provider's own
//!   host anywhere, another (a redirect) by the relays' rule. An install that reaches the internet
//!   another way (a proxy, own certificates) is not asked for from here.
//! - The time limit is for silence, as in Node: a long answer that keeps coming is not cut before
//!   `WHOLE`.
//! - One request is one request: trying again is provider_stalker.rs's. Only a kept connection that the
//!   portal had closed meanwhile is replaced at once; Node waits a second there.
//! - Nothing here unpacks `br`. An answer packed so is `PACKED_AS_BR`: whoever asked says what then, for
//!   not every request may go out twice.
//! - A file is read as it comes (`Downloads`): a playlist or a guide can be hundreds of MB.
//! - `Trouble` never holds an address, a command or a token: it may be logged.
//!
//! Unlike Node: a connection reset inside a body is not tried again (Node tells it from a closed one). And
//! packed JSON that stops in the middle is an answer cut short, not a text: read as one it holds no list.

#![allow(dead_code)] // wired by the lead

use crate::provider_brake::Failure;
use crate::provider_http::{Answer, Begun, Client, NoAnswer};
use crate::provider_pace::{KnobsNow, Later};
use crate::upstream::{Facts, Failed, Reach};
use bytes::Bytes;
use hyper::header::{self, HeaderMap, HeaderName};
use std::io::Read;
use std::sync::Arc;
use std::time::Duration;
use tokio::sync::mpsc;
use tokio::time::timeout;
use url::Url;

/// follow-redirects' own limit, which axios leaves as it is.
const MAX_REDIRECTS: usize = 21;
/// The most an answer may hold, packed and unpacked: more is an error, never a part of it. Node has no
/// limit here; the largest channel lists are some 20 MB.
const MAX_BODY: usize = 128 << 20;
/// No answer takes longer in all, redirects included (or twice the setting, when that is more).
const WHOLE: Duration = Duration::from_secs(600);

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

/// A request for a provider. It holds the account: no Debug.
#[derive(Clone)]
pub struct WireAsk {
    pub url: String,
    /// In their order and spelling; each value as `header_text` gives it. `Host` has none: it is that of
    /// the address, and stands where the client's own request has it.
    pub headers: Vec<(&'static str, String)>,
    pub timeout_ms: u64,
    /// The provider it is for: its own host may be at home.
    pub facts: Arc<Facts>,
}

/// The head of a request: Node writes one byte for each character up to U+00FF, and refuses others.
fn head_of(target: &str, url: &Url, headers: &[(&'static str, String)]) -> Option<Vec<u8>> {
    let host = url.host_str()?;
    let host = match url.port() {
        Some(port) => format!("{host}:{port}"),
        None => host.to_string(),
    };
    let mut head = format!("GET {target} HTTP/1.1\r\n");
    for (name, value) in headers {
        let value = if *name == "Host" { &host } else { value };
        head.push_str(name);
        head.push_str(": ");
        head.push_str(value);
        head.push_str("\r\n");
    }
    head.push_str("\r\n");
    head.chars()
        .map(|c| u8::try_from(u32::from(c)).ok())
        .collect()
}

/// The path and query as they are written, when they can stand in a request; else as the address reads.
fn target_of(written: &str, url: &Url) -> String {
    let path = written
        .split_once("://")
        .and_then(|(_, rest)| Some(&rest[rest.find('/')?..]))
        .filter(|path| path.bytes().all(|b| b.is_ascii_graphic() && b != b'#'));
    match (path, url.query()) {
        (Some(path), _) => path.to_string(),
        (None, Some(query)) => format!("{}?{query}", url.path()),
        (None, None) => url.path().to_string(),
    }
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
    pub const fn new(code: &'static str, is_retried: bool, is_down: bool) -> Self {
        Broken {
            code,
            status: None,
            is_retried,
            is_down,
        }
    }

    pub fn came_as_br(&self) -> bool {
        self.code == PACKED_AS_BR.code
    }

    pub fn in_answer(self, status: u16) -> Self {
        Broken {
            status: Some(status),
            is_retried: false,
            ..self
        }
    }
}

/// The answer came as `br`, which was offered as Node offers it.
pub const PACKED_AS_BR: Broken = Broken::new("ERR_PACKED_AS_BR", false, true);
pub const TOO_SLOW: Broken = Broken::new("ECONNABORTED", false, true);
pub const CUT: Broken = Broken::new("ERR_BAD_RESPONSE", false, false);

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
        // The provider was not reached.
        Failed::Proxy(_) => Broken::new("ERR_PROXY", true, true),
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
    /// Another status than 200 and 429, for a client whose error does not carry it (stalker.ts).
    Status(u16),
    /// Another status than 2xx and 429, for one whose error does (xtream-client.ts).
    Refused(u16),
    /// 429, after the retries there are.
    RateLimited {
        retry_after: Option<String>,
    },
    /// The portal refused the session twice.
    Unauthorized,
    /// The answer is not what was asked for.
    Unreadable(&'static str),
    /// A page, or nothing, where a sign-in call has an answer.
    NotReady,
    /// The portal gives this account no session.
    SignIn(&'static str),
    Blocked,
    /// Signing in failed because the portal could not be asked.
    Away,
    /// Signing in failed a moment ago and is not tried now (signInBrake.ts). `is_down`: the portal was
    /// not reached then.
    Paused {
        is_down: bool,
    },
    /// The portal asked to be left alone for longer than a person waits: not asked.
    Quiet,
    /// The profile was switched: nothing more goes to the old portal.
    Switched,
}

impl Trouble {
    /// providerDown.ts isProviderDown.
    pub fn is_down(&self) -> bool {
        match self {
            Trouble::Open | Trouble::Away => true,
            Trouble::Broken(broken) => broken.is_down,
            Trouble::Paused { is_down } => *is_down,
            _ => false,
        }
    }

    /// The HTTP status Node's error carries (`err.response.status`): it has none for a plain 500.
    pub fn status(&self) -> Option<u16> {
        match self {
            Trouble::Broken(broken) => broken.status,
            Trouble::RateLimited { .. } | Trouble::Quiet => Some(429),
            Trouble::Refused(status) => Some(*status),
            _ => None,
        }
    }

    pub fn is_refusal(&self) -> bool {
        matches!(self, Trouble::Status(401 | 403) | Trouble::Unauthorized)
    }

    /// The portal was reached and said something, if not what was asked. A 429 says nothing about a token.
    pub fn was_answered(&self) -> bool {
        match self {
            Trouble::Broken(broken) => broken.status.is_some(),
            Trouble::Status(_) | Trouble::NotReady => true,
            _ => false,
        }
    }

    /// For a failed sign-in: only a real refusal says something about the account.
    pub fn failure(&self) -> Failure {
        match self {
            Trouble::Blocked => Failure::Blocked,
            Trouble::SignIn(_) => Failure::Refused,
            trouble if trouble.is_refusal() => Failure::Refused,
            _ => Failure::Away,
        }
    }
}

/// `Accept-Encoding` as Node writes it, and without what nothing here unpacks.
pub fn codings(is_br_offered: bool) -> &'static str {
    if is_br_offered {
        "gzip, deflate, br"
    } else {
        "gzip, deflate"
    }
}

pub trait Wire: Send + Sync {
    fn send(&self, ask: WireAsk) -> Later<Result<Reply, Broken>>;
}

/// A file as it comes, whatever the answer's status.
pub struct Download {
    pub status: u16,
    /// `Content-Encoding`, in lower case.
    pub coding: String,
    pub pieces: mpsc::Receiver<Result<Bytes, Broken>>,
}

pub trait Downloads: Send + Sync {
    /// `timeout_ms` of the question is for silence, until the answer and in the middle of the file.
    fn open(&self, ask: WireAsk) -> Later<Result<Download, Broken>>;
}

/// Whether requests may leave. Off, but for the start-up value that also makes stalker.ts refuse to ask
/// (Node is started with this process's environment): never both.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct Power(bool);

impl Power {
    /// `PORTALCAST_PROVIDER=rust`.
    pub fn at_start() -> Power {
        Power(crate::rust_switch::is_rust("PORTALCAST_PROVIDER"))
    }

    /// `PORTALCAST_M3U=rust`: playlists have no session, so they move apart from the others.
    pub fn for_playlists() -> Power {
        Power(crate::rust_switch::is_rust("PORTALCAST_M3U"))
    }

    pub fn is_on(self) -> bool {
        self.0
    }

    #[cfg(test)]
    pub const ON: Power = Power(true);
}

/// The wire to real providers.
#[derive(Clone)]
pub struct HttpWire {
    client: Arc<Client>,
    knobs: KnobsNow,
    power: Power,
}

impl HttpWire {
    pub fn new(client: Client, knobs: KnobsNow, power: Power) -> Self {
        HttpWire {
            client: Arc::new(client),
            knobs,
            power,
        }
    }

    async fn exchange(self, ask: WireAsk) -> Result<Reply, Broken> {
        let limit = Duration::from_millis(ask.timeout_ms);
        let answer = timeout(WHOLE.max(limit * 2), self.follow(&ask, limit)).await;
        read(answer.map_err(|_| TOO_SLOW)??).await
    }

    async fn follow(&self, ask: &WireAsk, limit: Duration) -> Result<Answer, Broken> {
        let begun = self.open_last(ask, limit).await?;
        let whole = self.client.whole(begun, limit, MAX_BODY).await;
        whole.map_err(no_answer)
    }

    /// The answer at the end of the redirects.
    async fn open_last(&self, ask: &WireAsk, limit: Duration) -> Result<Begun, Broken> {
        let mut url = Url::parse(&ask.url).map_err(|_| broken(Failed::Address("text")))?;
        let mut target = target_of(&ask.url, &url);
        let mut headers = ask.headers.clone();
        let reach = Reach::Relay {
            home_network: (self.knobs)().home_network_streams,
        };
        for _ in 0..=MAX_REDIRECTS {
            let head = head_of(&target, &url, &headers);
            let head = head.ok_or(Broken::new("ERR_INVALID_CHAR", false, false))?;
            let where_to = (reach, &*ask.facts);
            let got = self.client.open(&url, &head, where_to, limit).await;
            let got = got.map_err(no_answer)?;
            if !(300..400).contains(&got.status) {
                return Ok(got);
            }
            let Some(next) = next_address(&got.headers, &url)? else {
                return Ok(got);
            };
            let rest = self.client.whole(got, limit, MAX_BODY).await;
            rest.map_err(no_answer)?;
            if leaves(&url, &next) {
                headers.retain(|(name, _)| !matches!(*name, "Authorization" | "Cookie"));
            }
            target = target_of("", &next);
            url = next;
        }
        Err(Broken::new("ERR_FR_TOO_MANY_REDIRECTS", true, false))
    }
}

impl HttpWire {
    async fn download(self, ask: WireAsk) -> Result<Download, Broken> {
        let limit = Duration::from_millis(ask.timeout_ms);
        let mut begun = self.open_last(&ask, limit).await?;
        let (status, coding) = (begun.status, coding_of(&begun.headers));
        let (pipe, pieces) = mpsc::channel(8);
        tokio::spawn(async move {
            loop {
                let piece = begun.piece(limit).await;
                let piece = piece.map_err(|why| {
                    let status = Some(status);
                    no_answer(NoAnswer { why, status })
                });
                let Some(piece) = piece.transpose() else {
                    self.client.done(begun);
                    return;
                };
                // Nobody reads on, or that was the end.
                let is_last = piece.is_err();
                if pipe.send(piece).await.is_err() || is_last {
                    return;
                }
            }
        });
        Ok(Download {
            status,
            coding,
            pieces,
        })
    }

    /// An outbound proxy or own certificates: from here the provider would see another address.
    fn may_send(&self, ask: &WireAsk) -> bool {
        self.power.is_on() && ask.facts.direct
    }
}

const SWITCHED_OFF: Broken = Broken::new("ERR_SWITCHED_OFF", false, false);

impl Wire for HttpWire {
    fn send(&self, ask: WireAsk) -> Later<Result<Reply, Broken>> {
        if !self.may_send(&ask) {
            return Box::pin(async { Err(SWITCHED_OFF) });
        }
        Box::pin(self.clone().exchange(ask))
    }
}

impl Downloads for HttpWire {
    fn open(&self, ask: WireAsk) -> Later<Result<Download, Broken>> {
        if !self.may_send(&ask) {
            return Box::pin(async { Err(SWITCHED_OFF) });
        }
        Box::pin(self.clone().download(ask))
    }
}

/// Why there is no whole answer, in Node's words.
fn no_answer(failed: NoAnswer) -> Broken {
    match failed.status {
        None => broken(failed.why),
        // The answer had begun: what Node's client says of its end, or of a silence in it.
        Some(status) => CUT.in_answer(status),
    }
}

fn text_of(headers: &HeaderMap, name: HeaderName) -> Option<String> {
    Some(headers.get(name)?.to_str().ok()?.to_string())
}

fn coding_of(headers: &HeaderMap) -> String {
    let coding = text_of(headers, header::CONTENT_ENCODING);
    coding.unwrap_or_default().to_lowercase()
}

/// Where an answer of the 300s leads; None: it is the answer.
fn next_address(headers: &HeaderMap, from: &Url) -> Result<Option<Url>, Broken> {
    let location = headers.get(header::LOCATION);
    let location = location.map(|l| String::from_utf8_lossy(l.as_bytes()));
    match location {
        Some(location) if !location.is_empty() => {
            let next = from.join(&location);
            next.map(Some)
                .map_err(|_| Broken::new("ERR_INVALID_URL", true, false))
        }
        _ => Ok(None),
    }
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

async fn read(answer: Answer) -> Result<Reply, Broken> {
    let status = answer.status;
    let retry_after = text_of(&answer.headers, header::RETRY_AFTER);
    let coding = coding_of(&answer.headers);
    // A list of 20 MB takes a while: not on a thread that serves requests.
    let data = tokio::task::spawn_blocking(move || {
        let (bytes, is_ended) = unpacked(answer.body, &coding, MAX_BODY)?;
        // A page or a refusal says what it says without its end; JSON, or nothing at all, does not.
        let text = bytes.strip_prefix("\u{feff}".as_bytes());
        let mut text = text.unwrap_or(&bytes).iter();
        let first = text.find(|b| !b.is_ascii_whitespace());
        let needs_its_end = matches!(first, None | Some(b'{' | b'['));
        let data = crate::provider_json::read_body(bytes)
            .map_err(|_| Broken::new("ERR_ODD_JSON", false, false))?;
        // What is no JSON comes back as a text.
        let is_cut = !is_ended && needs_its_end && data.starts_with('"');
        if is_cut && (200..300).contains(&status) {
            return Err(CUT);
        }
        Ok(data)
    })
    .await
    .unwrap_or(Err(CUT));
    let data: Arc<str> = match data {
        // What a refusal says is not read: its status is enough.
        Err(broken) if broken.came_as_br() && !(200..300).contains(&status) => "\"\"".into(),
        data => data.map_err(|broken| broken.in_answer(status))?,
    };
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

/// The body unpacked as axios does: by what it begins with, and what is there of one cut short. And whether
/// its end was there: some servers never send it, though the text is whole.
fn unpacked(bytes: Vec<u8>, coding: &str, most: usize) -> Result<(Vec<u8>, bool), Broken> {
    match coding {
        "br" => return Err(PACKED_AS_BR),
        "zstd" => return Err(Broken::new("ERR_CODING", false, false)),
        _ => {}
    }
    if !is_packed(coding) || bytes.is_empty() {
        return Ok((bytes, true));
    }
    let packed = &bytes[..];
    let mut out = Vec::new();
    // One more than may be: what is longer is an error, not the beginning of it.
    let limit = most as u64 + 1;
    let read = if packed.starts_with(&[0x1f, 0x8b]) {
        gunzip(packed, limit, &mut out)
    } else if coding == "deflate" && packed[0] != 0x78 {
        let reader = flate2::read::DeflateDecoder::new(packed);
        reader.take(limit).read_to_end(&mut out).map(drop)
    } else {
        let reader = flate2::read::ZlibDecoder::new(packed);
        reader.take(limit).read_to_end(&mut out).map(drop)
    };
    if out.len() > most {
        return Err(Broken::new("ERR_TOO_LARGE", false, false));
    }
    match read {
        Ok(()) => Ok((out, true)),
        Err(error) if error.kind() == std::io::ErrorKind::UnexpectedEof => Ok((out, false)),
        Err(_) => Err(Broken::new("Z_DATA_ERROR", false, false)),
    }
}

/// One gzip after the other. As in Node a zero after one is the end, whatever follows: some servers fill up with them.
fn gunzip(mut packed: &[u8], limit: u64, out: &mut Vec<u8>) -> std::io::Result<()> {
    loop {
        let left = limit.saturating_sub(out.len() as u64);
        let mut one = flate2::bufread::GzDecoder::new(packed).take(left);
        one.read_to_end(out)?;
        packed = one.into_inner().into_inner();
        if out.len() as u64 >= limit || matches!(packed.first(), None | Some(0)) {
            return Ok(());
        }
        // Too short for a head is not always one cut short: these bytes begin none.
        if packed.len() > 1 && !packed.starts_with(&[0x1f, 0x8b]) {
            return Err(std::io::ErrorKind::InvalidData.into());
        }
    }
}

#[cfg(test)]
#[path = "provider_wire_tests.rs"]
mod tests;
