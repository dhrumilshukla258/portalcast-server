//! GET requests whose head goes out byte for byte as it is given: a portal may know its devices by the
//! order and the spelling of their headers, and hyper writes them its own way (upstream.rs). Answers are
//! read by hyper. Where a request may lead is upstream.rs's to say (`Resolver::allowed`), for every
//! request, and the connection goes to an address that was checked.
//!
//! A connection is kept for the next request when its answer was read to the end. One that the other
//! side had closed meanwhile is replaced once, at once.
//!
//! `get` gives the answer whole; `open` gives it as it begins, for a file that is read piece by piece.

#![allow(dead_code)] // wired by the lead

use crate::provider_pace::locked;
use crate::upstream::{Facts, Failed, Reach, Resolver, host_key};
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
use tokio::net::TcpStream;
use tokio::time::{Instant, timeout};
use url::Url;

/// Node leaves connecting to the system, which gives up after about two minutes on Linux.
const CONNECT: Duration = Duration::from_secs(130);
/// An address that is not the last one is given up sooner.
const CONNECT_NEXT: Duration = Duration::from_secs(5);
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
    peer: IpAddr,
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
    kept: Mutex<Vec<Connection>>,
    /// Tests: every connection goes to this port of this machine, as plain HTTP.
    #[cfg(test)]
    pub(crate) detour: Option<u16>,
}

impl Client {
    pub fn new(resolver: Arc<Resolver>) -> Self {
        Client {
            resolver,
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

    /// The same up to where the answer's body begins.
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
        let allowed = self.resolver.allowed(url, reach, facts).await?;
        if let Some(kept) = self.take(&place, &allowed) {
            match begin(kept, head, limit).await {
                Ok(begun) => return Ok(begun),
                Err(Lost::Closed) => {}
                Err(Lost::For(failed)) => return Err(failed),
            }
        }
        let connection = self.connect(&place, &allowed).await?;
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
        let at = kept
            .iter()
            .rposition(|c| c.place == *place && allowed.contains(&c.peer))?;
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

    async fn connect(&self, place: &Place, allowed: &[IpAddr]) -> Result<Connection, Failed> {
        let (https, host, port) = place;
        #[cfg(test)]
        if let Some(port) = self.detour {
            let tcp = TcpStream::connect(("127.0.0.1", port)).await;
            let tcp = tcp.map_err(|e| Failed::Connect(e.kind().to_string()))?;
            return start(tcp, place, allowed[0]).await;
        }
        let mut why = Failed::Lookup;
        for (i, peer) in allowed.iter().enumerate() {
            let is_last = i + 1 == allowed.len();
            let limit = if is_last { CONNECT } else { CONNECT_NEXT };
            match timeout(limit, TcpStream::connect((*peer, *port))).await {
                Err(_) => why = Failed::Timeout("connecting"),
                Ok(Err(error)) => why = Failed::Connect(error.kind().to_string()),
                Ok(Ok(tcp)) => {
                    let _ = tcp.set_nodelay(true);
                    if !https {
                        return start(tcp, place, *peer).await;
                    }
                    let config = crate::http_out::tls_config();
                    let config = config.ok_or(Failed::Tls("no root certificates"))?;
                    let name = rustls::pki_types::ServerName::try_from(host.clone());
                    let name = name.map_err(|_| Failed::Tls("name"))?;
                    let tls = tokio_rustls::TlsConnector::from(config).connect(name, tcp);
                    let tls = timeout(CONNECT, tls).await;
                    let tls = tls.map_err(|_| Failed::Timeout("connecting"))?;
                    let tls = tls.map_err(|_| Failed::Tls("handshake"))?;
                    return start(tls, place, *peer).await;
                }
            }
        }
        Err(why)
    }
}

/// Sends `head` and waits for an answer to begin.
async fn begin(mut connection: Connection, head: &[u8], limit: Duration) -> Result<Begun, Lost> {
    let is_ready = timeout(Duration::from_secs(1), connection.sender.ready()).await;
    if !matches!(is_ready, Ok(Ok(()))) {
        return Err(Lost::Closed);
    }
    *locked(&connection.next) = head.to_vec();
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

async fn start<T>(io: T, place: &Place, peer: IpAddr) -> Result<Connection, Failed>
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
        sender,
        next,
        since: Instant::now(),
        _task: Running(task.abort_handle()),
    })
}
