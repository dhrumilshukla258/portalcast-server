//! GET requests whose head goes out byte for byte as it is given: a portal may know its devices by the
//! order and the spelling of their headers, and hyper writes them its own way (upstream.rs). Answers are
//! read by hyper. Where a request may lead is upstream.rs's to say (`Resolver::allowed`), for every
//! request, and the connection goes to an address that was checked, or to the outbound proxy (outbound_way.rs).
//!
//! A connection is kept for the next request when its answer was read to the end. One that the other
//! side had closed meanwhile is replaced once, at once.
//!
//! `get` gives the answer whole; `open` gives it as it begins, for a file that is read piece by piece.

#![allow(dead_code)] // wired by the lead

use crate::outbound_way::{By, Proxy, Ways};
use crate::provider_pace::locked;
use crate::upstream::{Facts, Failed, Reach, Resolver, first_to_answer, host_key};
use bytes::Bytes;
use http_body_util::{BodyExt, Empty};
use hyper::Request;
use hyper::body::Incoming;
use hyper::client::conn::http1::{Builder, SendRequest};
use hyper::header::{HOST, HeaderMap};
use hyper_util::rt::TokioIo;
use std::io;
use std::net::IpAddr;
use std::pin::Pin;
use std::sync::{Arc, Mutex};
use std::task::{Context, Poll, ready};
use std::time::Duration;
use tokio::io::{AsyncRead, AsyncWrite, ReadBuf};
#[cfg(test)]
use tokio::net::TcpStream;
use tokio::time::{Instant, timeout};
use url::Url;

const KEPT: usize = 5;
const KEPT_FOR: Duration = Duration::from_secs(30);

pub struct Answer {
    pub status: u16,
    pub headers: HeaderMap,
    pub body: Vec<u8>,
}

/// An answer that has begun. Dropped before its end, it closes the connection.
pub struct Begun {
    pub status: u16,
    pub headers: HeaderMap,
    body: Incoming,
    connection: Connection,
}

impl Begun {
    /// The next piece of the body; None: that was all. `limit`: for silence.
    pub async fn piece(&mut self, limit: Duration) -> Result<Option<Bytes>, Failed> {
        loop {
            let Ok(frame) = timeout(limit, self.body.frame()).await else {
                return Err(Failed::Timeout("silent body"));
            };
            match frame {
                None => return Ok(None),
                Some(Err(_)) => return Err(Failed::Closed),
                Some(Ok(frame)) => {
                    if let Ok(data) = frame.into_data() {
                        return Ok(Some(data));
                    }
                }
            }
        }
    }
}

/// Why there is none, and the status when it had begun.
pub struct NoAnswer {
    pub why: Failed,
    pub status: Option<u16>,
}

impl From<Failed> for NoAnswer {
    fn from(why: Failed) -> Self {
        NoAnswer { why, status: None }
    }
}

/// HTTPS or not, the host as compared, and the port.
type Place = (bool, String, u16);

/// A stream on which each head hyper writes is replaced by the one given for it.
struct Exact<T> {
    io: T,
    /// The head of the next request.
    next: Arc<Mutex<Vec<u8>>>,
    /// What hyper has written of its own.
    seen: Vec<u8>,
    out: Vec<u8>,
}

impl<T: AsyncRead + Unpin> AsyncRead for Exact<T> {
    fn poll_read(
        self: Pin<&mut Self>,
        cx: &mut Context<'_>,
        buf: &mut ReadBuf<'_>,
    ) -> Poll<io::Result<()>> {
        Pin::new(&mut self.get_mut().io).poll_read(cx, buf)
    }
}

impl<T: AsyncWrite + Unpin> AsyncWrite for Exact<T> {
    fn poll_write(
        self: Pin<&mut Self>,
        _cx: &mut Context<'_>,
        buf: &[u8],
    ) -> Poll<io::Result<usize>> {
        let me = self.get_mut();
        me.seen.extend_from_slice(buf);
        // There is no body: what is written is one head after the other.
        if me.seen.ends_with(b"\r\n\r\n") {
            me.seen.clear();
            me.out.append(&mut locked(&me.next));
        }
        Poll::Ready(Ok(buf.len()))
    }

    /// hyper always comes here after a head.
    fn poll_flush(self: Pin<&mut Self>, cx: &mut Context<'_>) -> Poll<io::Result<()>> {
        let me = self.get_mut();
        while !me.out.is_empty() {
            let n = ready!(Pin::new(&mut me.io).poll_write(cx, &me.out))?;
            if n == 0 {
                return Poll::Ready(Err(io::ErrorKind::WriteZero.into()));
            }
            me.out.drain(..n);
        }
        Pin::new(&mut me.io).poll_flush(cx)
    }

    fn poll_shutdown(self: Pin<&mut Self>, cx: &mut Context<'_>) -> Poll<io::Result<()>> {
        Pin::new(&mut self.get_mut().io).poll_shutdown(cx)
    }
}

struct Running(tokio::task::AbortHandle);

impl Drop for Running {
    fn drop(&mut self) {
        self.0.abort();
    }
}

struct Connection {
    place: Place,
    /// None: judged by its name alone, behind a proxy.
    peer: Option<IpAddr>,
    /// The proxy that reads the requests itself.
    reader: Option<Arc<Proxy>>,
    sender: SendRequest<Empty<Bytes>>,
    next: Arc<Mutex<Vec<u8>>>,
    since: Instant,
    /// Dropped with the connection, which closes it.
    _task: Running,
}

/// How one request on one connection went wrong.
enum Lost {
    /// It closed before an answer began.
    Closed,
    For(NoAnswer),
}

pub struct Client {
    resolver: Arc<Resolver>,
    by: By,
    ways: Arc<Ways>,
    kept: Mutex<Vec<Connection>>,
    /// Tests: every connection goes to this port of this machine, as plain HTTP.
    #[cfg(test)]
    pub detour: Option<u16>,
}

impl Client {
    pub fn new(resolver: Arc<Resolver>) -> Self {
        Self::asking(resolver, By::Axios)
    }

    /// For what Node asks for by fetch.
    pub fn fetching(resolver: Arc<Resolver>) -> Self {
        Self::asking(resolver, By::Fetch)
    }

    fn asking(resolver: Arc<Resolver>, by: By) -> Self {
        Client {
            resolver,
            by,
            ways: Ways::here(),
            kept: Mutex::default(),
            #[cfg(test)]
            detour: None,
        }
    }

    /// Sends `head` to where `url` leads and reads the answer whole. `limit`: for silence. A redirect is
    /// an answer.
    pub async fn get(
        &self,
        url: &Url,
        head: &[u8],
        (reach, facts): (Reach, &Facts),
        limit: Duration,
        max_body: usize,
    ) -> Result<Answer, NoAnswer> {
        let begun = self.open(url, head, (reach, facts), limit).await?;
        self.whole(begun, limit, max_body).await
    }

    /// The same up to where the answer's body begins. Connecting may take `limit` too, as with axios.
    pub async fn open(
        &self,
        url: &Url,
        head: &[u8],
        (reach, facts): (Reach, &Facts),
        limit: Duration,
    ) -> Result<Begun, NoAnswer> {
        if !url.username().is_empty() || url.password().is_some() {
            return Err(Failed::Address("account").into());
        }
        let place = place_of(url)?;
        let way = self.ways.to(self.by, place.0, &place.1, place.2);
        let allowed = match way {
            None => self.resolver.allowed(url, reach, facts).await?,
            Some(_) => self.resolver.allowed_through(url, reach, facts).await?,
        };
        if let Some(kept) = self.take(&place, &allowed) {
            match begin(kept, head, limit).await {
                Ok(begun) => return Ok(begun),
                Err(Lost::Closed) => {}
                Err(Lost::For(failed)) => return Err(failed),
            }
        }
        let connected = timeout(limit, self.connect(&place, &allowed, way)).await;
        let connection = connected.map_err(|_| Failed::Timeout("connecting"))??;
        let got = begin(connection, head, limit).await;
        got.map_err(|lost| match lost {
            Lost::Closed => Failed::Closed.into(),
            Lost::For(failed) => failed,
        })
    }

    /// The rest of an answer.
    pub async fn whole(
        &self,
        mut begun: Begun,
        limit: Duration,
        max_body: usize,
    ) -> Result<Answer, NoAnswer> {
        let mut body = Vec::new();
        let status = Some(begun.status);
        while let Some(piece) = begun
            .piece(limit)
            .await
            .map_err(|why| NoAnswer { why, status })?
        {
            if body.len() + piece.len() > max_body {
                let why = Failed::Closed;
                return Err(NoAnswer { why, status });
            }
            body.extend_from_slice(&piece);
        }
        let (status, headers) = (begun.status, std::mem::take(&mut begun.headers));
        self.done(begun);
        Ok(Answer {
            status,
            headers,
            body,
        })
    }

    /// An answer was read to its end: its connection is there for the next request.
    pub fn done(&self, begun: Begun) {
        self.keep(begun.connection);
    }

    fn take(&self, place: &Place, allowed: &[IpAddr]) -> Option<Connection> {
        let mut kept = locked(&self.kept);
        kept.retain(|c| !c.sender.is_closed() && c.since.elapsed() < KEPT_FOR);
        let may_lead = |c: &Connection| match c.peer {
            Some(peer) => allowed.contains(&peer),
            None => allowed.is_empty(),
        };
        let at = kept
            .iter()
            .rposition(|c| c.place == *place && may_lead(c))?;
        Some(kept.remove(at))
    }

    fn keep(&self, mut connection: Connection) {
        if connection.sender.is_closed() {
            return;
        }
        connection.since = Instant::now();
        let mut kept = locked(&self.kept);
        if kept.len() >= KEPT {
            kept.remove(0);
        }
        kept.push(connection);
    }

    async fn connect(
        &self,
        place: &Place,
        allowed: &[IpAddr],
        way: Option<Arc<Proxy>>,
    ) -> Result<Connection, Failed> {
        let (https, host, port) = place;
        #[cfg(test)]
        if let Some(port) = self.detour {
            let tcp = TcpStream::connect(("127.0.0.1", port)).await;
            let tcp = tcp.map_err(|e| Failed::Connect(e.kind().to_string()))?;
            return start(tcp, place, Some(allowed[0]), None).await;
        }
        if let Some(proxy) = way {
            if !https && self.resolver.goes_by_name(allowed) {
                let peer = allowed.first().copied();
                let wire = proxy.open(None).await?;
                return start(wire, place, peer, Some(proxy)).await;
            }
            let (wire, peer) = proxy.open_to(host, allowed, *port, *https).await?;
            if !https {
                return start(wire, place, peer, None).await;
            }
            return start(encrypted(host, wire).await?, place, peer, None).await;
        }
        let (tcp, peer) = first_to_answer(allowed, *port).await?;
        let _ = tcp.set_nodelay(true);
        if !https {
            return start(tcp, place, Some(peer), None).await;
        }
        start(encrypted(host, tcp).await?, place, Some(peer), None).await
    }
}

async fn encrypted<T>(host: &str, stream: T) -> Result<tokio_rustls::client::TlsStream<T>, Failed>
where
    T: AsyncRead + AsyncWrite + Unpin,
{
    let tls = crate::upstream::secured(host, stream).await;
    tls.map_err(|failed| match failed {
        Failed::Tls(why @ ("no root certificates" | "name")) => Failed::Tls(why),
        _ => Failed::Tls("handshake"),
    })
}

/// The same head for a proxy that asks for an http address itself: with the whole address, and who asks the proxy.
fn for_reader(head: &[u8], (_, host, port): &Place, account: Option<&[u8]>) -> Vec<u8> {
    let origin = crate::outbound_way::origin(host, *port);
    // After the method.
    let at = head.iter().position(|b| *b == b' ').map_or(0, |at| at + 1);
    let mut out = [&head[..at], origin.as_bytes(), &head[at..]].concat();
    if let Some(account) = account {
        // Before the empty line at the end.
        out.truncate(out.len().saturating_sub(2));
        for part in [&b"Proxy-Authorization: "[..], account, b"\r\n\r\n"] {
            out.extend_from_slice(part);
        }
    }
    out
}

/// Sends `head` and waits for an answer to begin.
async fn begin(mut connection: Connection, head: &[u8], limit: Duration) -> Result<Begun, Lost> {
    let is_ready = timeout(Duration::from_secs(1), connection.sender.ready()).await;
    if !matches!(is_ready, Ok(Ok(()))) {
        return Err(Lost::Closed);
    }
    let head = match &connection.reader {
        None => head.to_vec(),
        Some(proxy) => {
            let account = proxy.authorization().map(|account| account.as_bytes());
            for_reader(head, &connection.place, account)
        }
    };
    *locked(&connection.next) = head;
    // Only its end is looked at: `Exact` sends the other.
    let request = Request::builder().header(HOST, "-").body(Empty::new());
    let request = request.map_err(|_| Lost::For(Failed::Http.into()))?;
    let answer = timeout(limit, connection.sender.send_request(request)).await;
    let answer = match answer {
        Ok(Ok(answer)) => answer,
        Ok(Err(error)) if error.is_parse() => return Err(Lost::For(Failed::Http.into())),
        Ok(Err(_)) => return Err(Lost::Closed),
        Err(_) => return Err(Lost::For(Failed::Timeout("first byte").into())),
    };
    let (parts, body) = answer.into_parts();
    if connection.reader.is_some() && parts.status.as_u16() == 407 {
        return Err(Lost::For(crate::outbound_way::refused(407).into()));
    }
    Ok(Begun {
        status: parts.status.as_u16(),
        headers: parts.headers,
        body,
        connection,
    })
}

fn place_of(url: &Url) -> Result<Place, Failed> {
    let https = match url.scheme() {
        "http" => false,
        "https" => true,
        _ => return Err(Failed::Address("scheme")),
    };
    let host = url.host_str().ok_or(Failed::Address("host"))?;
    let port = url.port_or_known_default().ok_or(Failed::Address("port"))?;
    Ok((https, host_key(host), port))
}

async fn start<T>(
    io: T,
    place: &Place,
    peer: Option<IpAddr>,
    reader: Option<Arc<Proxy>>,
) -> Result<Connection, Failed>
where
    T: AsyncRead + AsyncWrite + Unpin + Send + 'static,
{
    let next = Arc::new(Mutex::new(Vec::new()));
    let io = Exact {
        io,
        next: next.clone(),
        seen: Vec::new(),
        out: Vec::new(),
    };
    let shaken = Builder::new().handshake(TokioIo::new(io)).await;
    let (sender, connection) = shaken.map_err(|_| Failed::Closed)?;
    let task = tokio::spawn(async move {
        let _ = connection.await;
    });
    Ok(Connection {
        place: place.clone(),
        peer,
        reader,
        sender,
        next,
        since: Instant::now(),
        _task: Running(task.abort_handle()),
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    /// On Linux a machine whose queue of new connections is full does not answer, as one that is off.
    #[cfg(target_os = "linux")]
    #[tokio::test]
    async fn an_address_that_does_not_answer_holds_nobody_up() {
        use crate::upstream::Place as Host;
        use tokio::net::{TcpListener, TcpSocket};

        let alive = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let port = alive.local_addr().unwrap().port();
        let silent = TcpSocket::new_v4().unwrap();
        silent.bind(([127, 0, 0, 2], port).into()).unwrap();
        let _silent = silent.listen(1).unwrap();
        let mut waiting = Vec::new();
        while let Ok(tcp) = timeout(
            Duration::from_millis(300),
            TcpStream::connect(("127.0.0.2", port)),
        )
        .await
        {
            waiting.push(tcp.unwrap());
            assert!(waiting.len() < 100, "its queue is never full");
        }

        let client = Client::new(Arc::default());
        let both: [IpAddr; 2] = [[127, 0, 0, 2].into(), [127, 0, 0, 1].into()];
        let place = (false, "tv.invalid".to_string(), port);
        let connected = timeout(Duration::from_secs(3), client.connect(&place, &both, None)).await;
        let connection = connected.expect("the next address waits").unwrap();
        assert_eq!(connection.peer, Some(both[1]));

        // The only address: given up when the caller's time is over.
        let facts = Facts {
            provider: Some(Host {
                host: "127.0.0.2".into(),
                port,
            }),
            ..Facts::default()
        };
        let url = Url::parse(&format!("http://127.0.0.2:{port}/")).unwrap();
        let reach = Reach::Relay {
            home_network: false,
        };
        let limit = Duration::from_millis(300);
        let asked = client.open(&url, b"", (reach, &facts), limit);
        let got = timeout(Duration::from_secs(3), asked).await;
        let failed = got.expect("no end to it").err().unwrap();
        assert_eq!(failed.why, Failed::Timeout("connecting"));
    }

    #[test]
    fn a_proxy_is_given_the_whole_address_and_the_rest_as_it_is() {
        let head = b"GET /a?b=/c HTTP/1.1\r\nhost: portal.invalid\r\nX-Odd: 1\r\n\r\n";
        let place = |host: &str, port| (false, host.to_string(), port);
        let got = for_reader(head, &place("portal.invalid", 80), None);
        let wanted =
            "GET http://portal.invalid/a?b=/c HTTP/1.1\r\nhost: portal.invalid\r\nX-Odd: 1\r\n\r\n";
        assert_eq!(String::from_utf8(got).unwrap(), wanted);
        let got = for_reader(head, &place("2001:db8::1", 8080), Some(b"Basic abc"));
        let wanted = "GET http://[2001:db8::1]:8080/a?b=/c HTTP/1.1\r\nhost: portal.invalid\r\nX-Odd: 1\r\nProxy-Authorization: Basic abc\r\n\r\n";
        assert_eq!(String::from_utf8(got).unwrap(), wanted);
    }
}
