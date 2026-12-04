//! The front door: Rust takes every request on the public port (`PORT`, 3000 by default, on
//! all addresses, as the Node server did) and forwards it to the Node server it starts as a
//! child. Node listens on a Unix socket in a private folder (a random loopback port on
//! Windows), so no other local process can reach it. If either process stops, both stop.
//!
//! Node cannot see who connected through a socket, so each forwarded request carries the
//! client's address in `x-portalcast-peer`, vouched for by `x-portalcast-front`: a token made
//! fresh at every start and handed to Node in its environment (src/infra/frontDoor.ts). Those
//! two headers are removed from what clients send, so nobody can choose their own address.
//! WebSocket upgrades (socket.io) are passed through as a byte pipe.
//!
//! With `TLS_CERT_PATH` and `TLS_KEY_PATH` set, Node still serves HTTPS on the public port
//! itself and this binary only starts it, until TLS moves to Rust.

use crate::body::{self, Body, BoxError};
use http_body_util::BodyExt;
use hyper::body::Incoming;
use hyper::header::{self, HeaderMap, HeaderName, HeaderValue};
use hyper::service::service_fn;
use hyper::{Request, Response, StatusCode};
use hyper_util::rt::{TokioIo, TokioTimer};
use std::net::IpAddr;
use std::path::PathBuf;
use std::process::{ExitCode, Stdio};
use std::sync::Arc;
use std::time::Duration;
use tokio::net::TcpListener;
use tokio::process::{Child, Command};

/// Node's default header limit and header timeout, so clients see the same limits as before.
const MAX_HEADER_BYTES: usize = 16 * 1024;
const HEADER_TIMEOUT: Duration = Duration::from_secs(60);
/// After a stop signal Node gets this long to exit once its stdin pipe closes.
const NODE_STOP_TIMEOUT: Duration = Duration::from_secs(10);
/// Start-up can run long storage migrations, so there is no deadline; this is how often a
/// line says it is still waiting.
const NODE_WAIT_LOG: Duration = Duration::from_secs(30);

const FRONT: HeaderName = HeaderName::from_static("x-portalcast-front");
const PEER: HeaderName = HeaderName::from_static("x-portalcast-peer");

/// Where the Node server listens.
#[derive(Clone, Debug)]
pub enum Upstream {
    #[cfg(unix)]
    Socket(PathBuf),
    #[cfg(not(unix))]
    Tcp(std::net::SocketAddr),
}

struct State {
    upstream: Upstream,
    token: HeaderValue,
}

fn env(name: &str) -> Option<String> {
    std::env::var(name).ok().filter(|v| !v.is_empty())
}

fn log(event: serde_json::Value) {
    eprintln!("{event}");
}

fn fail(stage: &str, error: &str) -> ExitCode {
    log(serde_json::json!({ "event": "front_failed", "stage": stage, "error": error }));
    ExitCode::FAILURE
}

pub fn run() -> ExitCode {
    let workers = std::thread::available_parallelism()
        .map_or(1, |n| n.get())
        .min(4);
    let runtime = tokio::runtime::Builder::new_multi_thread()
        .worker_threads(workers)
        .max_blocking_threads(8)
        .enable_all()
        .build();
    match runtime {
        Ok(runtime) => runtime.block_on(serve()),
        Err(error) => fail("runtime", &error.to_string()),
    }
}

async fn serve() -> ExitCode {
    let port: u16 = match env("PORT").map(|p| p.parse()) {
        None => 3000,
        Some(Ok(port)) if port > 0 => port,
        _ => return fail("config", "invalid PORT"),
    };
    if env("TLS_CERT_PATH").is_some() && env("TLS_KEY_PATH").is_some() {
        return node_alone().await;
    }
    let token = match new_token() {
        Ok(token) => token,
        Err(error) => return fail("token", &error),
    };
    let (mut child, upstream) = match start_node(&token) {
        Ok(started) => started,
        Err(error) => return fail("node_start", &error),
    };
    // Held here: tokio's `wait` closes a child's stdin, and Node stops when this pipe closes.
    let pipe = child.stdin.take();
    if let Err(error) = wait_healthy(&upstream, &mut child).await {
        let _ = child.kill().await;
        return fail("node_health", &error);
    }
    let listener = match TcpListener::bind(("0.0.0.0", port)).await {
        Ok(listener) => listener,
        Err(error) => {
            let _ = child.kill().await;
            return fail("listen", &error.to_string());
        }
    };
    log(serde_json::json!({ "event": "front_listening", "port": port }));

    let state = Arc::new(State {
        upstream,
        token: match HeaderValue::from_str(&token) {
            Ok(value) => value,
            Err(error) => return fail("token", &error.to_string()),
        },
    });
    let code = tokio::select! {
        status = child.wait() => {
            log(serde_json::json!({ "event": "node_exited", "status": status.ok().and_then(|s| s.code()) }));
            return ExitCode::FAILURE;
        }
        () = accept_loop(listener, state.clone()) => ExitCode::FAILURE,
        () = shutdown_signal() => ExitCode::SUCCESS,
    };
    drop(pipe);
    if tokio::time::timeout(NODE_STOP_TIMEOUT, child.wait())
        .await
        .is_err()
    {
        let _ = child.kill().await;
    }
    #[cfg(unix)]
    {
        let Upstream::Socket(path) = &state.upstream;
        let _ = std::fs::remove_file(path);
    }
    code
}

/// HTTPS installs: Node keeps the public port and serves TLS itself, as before the front door.
async fn node_alone() -> ExitCode {
    log(
        serde_json::json!({ "event": "front_skipped", "reason": "TLS_CERT_PATH is set: Node serves HTTPS itself" }),
    );
    let mut child = match Command::new(node_binary())
        .arg(node_entry())
        .stdin(Stdio::null())
        .stdout(Stdio::inherit())
        .stderr(Stdio::inherit())
        .kill_on_drop(true)
        .spawn()
    {
        Ok(child) => child,
        Err(error) => return fail("node_start", &format!("cannot start Node: {error}")),
    };
    tokio::select! {
        status = child.wait() => match status.ok().and_then(|s| s.code()) {
            Some(code) => ExitCode::from(u8::try_from(code).unwrap_or(1)),
            None => ExitCode::FAILURE,
        },
        () = shutdown_signal() => {
            let _ = child.kill().await;
            ExitCode::SUCCESS
        }
    }
}

fn new_token() -> Result<String, String> {
    let mut raw = [0u8; 32];
    getrandom::fill(&mut raw).map_err(|e| e.to_string())?;
    Ok(raw.iter().map(|b| format!("{b:02x}")).collect())
}

async fn accept_loop(listener: TcpListener, state: Arc<State>) {
    loop {
        let (stream, address) = match listener.accept().await {
            Ok(accepted) => accepted,
            Err(_) => {
                // Out of file descriptors or similar: back off instead of spinning.
                tokio::time::sleep(Duration::from_millis(50)).await;
                continue;
            }
        };
        let _ = stream.set_nodelay(true);
        let peer = address.ip().to_canonical();
        let state = state.clone();
        tokio::spawn(async move {
            let service = service_fn(move |request| {
                let state = state.clone();
                async move { Ok::<_, std::convert::Infallible>(forward(request, &state, peer).await) }
            });
            let _ = hyper::server::conn::http1::Builder::new()
                .timer(TokioTimer::new())
                .header_read_timeout(HEADER_TIMEOUT)
                .max_buf_size(MAX_HEADER_BYTES)
                .keep_alive(true)
                .serve_connection(TokioIo::new(stream), service)
                .with_upgrades()
                .await;
        });
    }
}

async fn shutdown_signal() {
    #[cfg(unix)]
    {
        use tokio::signal::unix::{SignalKind, signal};
        match signal(SignalKind::terminate()) {
            Ok(mut term) => {
                tokio::select! {
                    _ = term.recv() => {}
                    _ = tokio::signal::ctrl_c() => {}
                }
            }
            Err(_) => {
                let _ = tokio::signal::ctrl_c().await;
            }
        }
    }
    #[cfg(not(unix))]
    {
        let _ = tokio::signal::ctrl_c().await;
    }
}

fn unavailable() -> Response<Body> {
    let mut response = Response::new(body::empty());
    *response.status_mut() = StatusCode::SERVICE_UNAVAILABLE;
    let headers = response.headers_mut();
    headers.insert(header::CACHE_CONTROL, HeaderValue::from_static("no-store"));
    headers.insert(header::RETRY_AFTER, HeaderValue::from_static("1"));
    response
}

/// Headers that describe one connection, not the message, and so are never forwarded.
fn strip_hop_by_hop(headers: &mut HeaderMap) {
    let listed: Vec<HeaderName> = headers
        .get_all(header::CONNECTION)
        .iter()
        .filter_map(|v| v.to_str().ok())
        .flat_map(|v| v.split(','))
        .filter_map(|name| HeaderName::from_bytes(name.trim().as_bytes()).ok())
        .collect();
    for name in listed {
        headers.remove(name);
    }
    for name in [
        header::CONNECTION,
        header::TE,
        header::TRAILER,
        header::TRANSFER_ENCODING,
        header::UPGRADE,
        header::PROXY_AUTHORIZATION,
        header::PROXY_AUTHENTICATE,
    ] {
        headers.remove(name);
    }
    headers.remove("keep-alive");
    headers.remove("proxy-connection");
}

/// The protocol a request asks to switch to (`Connection: upgrade` + `Upgrade: websocket`).
fn upgrade_of(headers: &HeaderMap) -> Option<HeaderValue> {
    let asks = headers
        .get_all(header::CONNECTION)
        .iter()
        .filter_map(|v| v.to_str().ok())
        .flat_map(|v| v.split(','))
        .any(|token| token.trim().eq_ignore_ascii_case("upgrade"));
    if asks {
        headers.get(header::UPGRADE).cloned()
    } else {
        None
    }
}

/// The headers Node receives: the client's, without connection-only ones and without any
/// front-door header the client sent, plus the address we saw and the token that vouches for it.
fn upstream_headers(
    headers: &mut HeaderMap,
    token: &HeaderValue,
    peer: IpAddr,
    upgrade: Option<HeaderValue>,
) {
    strip_hop_by_hop(headers);
    headers.remove(&FRONT);
    headers.remove(&PEER);
    if let Some(protocol) = upgrade {
        headers.insert(header::CONNECTION, HeaderValue::from_static("upgrade"));
        headers.insert(header::UPGRADE, protocol);
    }
    headers.insert(FRONT, token.clone());
    if let Ok(value) = HeaderValue::from_str(&peer.to_string()) {
        headers.insert(PEER, value);
    }
}

async fn forward(mut request: Request<Incoming>, state: &State, peer: IpAddr) -> Response<Body> {
    let upgrade = upgrade_of(request.headers());
    let client_side = upgrade.as_ref().map(|_| hyper::upgrade::on(&mut request));
    let (mut parts, incoming) = request.into_parts();
    upstream_headers(&mut parts.headers, &state.token, peer, upgrade);
    let target = parts.uri.path_and_query().map_or("/", |p| p.as_str());
    parts.uri = match target.parse() {
        Ok(uri) => uri,
        Err(_) => {
            let mut response = Response::new(body::empty());
            *response.status_mut() = StatusCode::BAD_REQUEST;
            return response;
        }
    };
    parts.version = hyper::Version::HTTP_11;
    let outgoing = Request::from_parts(parts, incoming.map_err(BoxError::from).boxed_unsync());
    let mut response = match send(&state.upstream, outgoing).await {
        Ok(response) => response,
        Err(error) => {
            log(serde_json::json!({ "event": "forward_failed", "error": error.to_string() }));
            return unavailable();
        }
    };
    if response.status() == StatusCode::SWITCHING_PROTOCOLS {
        // Node accepted the upgrade: once both sides have switched, pipe bytes both ways.
        if let Some(client_side) = client_side {
            let node_side = hyper::upgrade::on(&mut response);
            tokio::spawn(async move {
                if let (Ok(client), Ok(node)) = tokio::join!(client_side, node_side) {
                    let mut client = TokioIo::new(client);
                    let mut node = TokioIo::new(node);
                    let _ = tokio::io::copy_bidirectional(&mut client, &mut node).await;
                }
            });
        }
        let (parts, _) = response.into_parts();
        return Response::from_parts(parts, body::empty());
    }
    let (mut parts, incoming) = response.into_parts();
    strip_hop_by_hop(&mut parts.headers);
    Response::from_parts(parts, incoming.map_err(BoxError::from).boxed_unsync())
}

/// Sends one request to Node on a fresh connection; the socket is local, so setup is cheap.
async fn send(upstream: &Upstream, request: Request<Body>) -> Result<Response<Incoming>, BoxError> {
    macro_rules! exchange {
        ($stream:expr) => {{
            let (mut sender, connection) =
                hyper::client::conn::http1::handshake(TokioIo::new($stream)).await?;
            tokio::spawn(async move {
                let _ = connection.with_upgrades().await;
            });
            Ok(sender.send_request(request).await?)
        }};
    }
    match upstream {
        #[cfg(unix)]
        Upstream::Socket(path) => exchange!(tokio::net::UnixStream::connect(path).await?),
        #[cfg(not(unix))]
        Upstream::Tcp(address) => {
            let stream = tokio::net::TcpStream::connect(address).await?;
            let _ = stream.set_nodelay(true);
            exchange!(stream)
        }
    }
}

/// The Node binary: `PORTALCAST_NODE`, else a `node` shipped beside this binary, else `node` on PATH.
fn node_binary() -> PathBuf {
    if let Some(node) = env("PORTALCAST_NODE") {
        return node.into();
    }
    let name = if cfg!(windows) { "node.exe" } else { "node" };
    std::env::current_exe()
        .ok()
        .and_then(|exe| exe.parent().map(|dir| dir.join(name)))
        .filter(|path| path.is_file())
        .unwrap_or_else(|| name.into())
}

fn node_entry() -> String {
    env("PORTALCAST_NODE_ENTRY").unwrap_or_else(|| "dist/server.js".into())
}

/// A folder only this user can open, for Node's socket.
#[cfg(unix)]
fn private_dir() -> Result<PathBuf, String> {
    use std::os::unix::fs::{DirBuilderExt, PermissionsExt};
    let dir = std::env::temp_dir().join(format!("portalcast-front-{}", std::process::id()));
    match std::fs::DirBuilder::new().mode(0o700).create(&dir) {
        Ok(()) => {}
        // A restarted container keeps /tmp and its PID: reuse the folder, private again.
        Err(e) if e.kind() == std::io::ErrorKind::AlreadyExists => {
            std::fs::set_permissions(&dir, std::fs::Permissions::from_mode(0o700))
                .map_err(|e| e.to_string())?;
        }
        Err(e) => return Err(e.to_string()),
    }
    Ok(dir)
}

fn start_node(token: &str) -> Result<(Child, Upstream), String> {
    let mut command = Command::new(node_binary());
    command
        .arg(node_entry())
        .env("PORTALCAST_FRONT_TOKEN", token)
        // Node stops when this pipe closes, so it never outlives the front door, even after a crash.
        .env("PORTALCAST_PARENT_STDIN", "1")
        .stdin(Stdio::piped())
        .stdout(Stdio::inherit())
        .stderr(Stdio::inherit())
        .kill_on_drop(true);
    #[cfg(unix)]
    let upstream = {
        let path = private_dir()?.join("node.sock");
        let _ = std::fs::remove_file(&path);
        command.env("PORTALCAST_LISTEN_SOCKET", &path);
        Upstream::Socket(path)
    };
    #[cfg(not(unix))]
    let upstream = {
        let probe = std::net::TcpListener::bind("127.0.0.1:0").map_err(|e| e.to_string())?;
        let address = probe.local_addr().map_err(|e| e.to_string())?;
        drop(probe);
        command.env("PORT", address.port().to_string());
        Upstream::Tcp(address)
    };
    let child = command
        .spawn()
        .map_err(|e| format!("cannot start Node: {e}"))?;
    Ok((child, upstream))
}

async fn wait_healthy(upstream: &Upstream, child: &mut Child) -> Result<(), String> {
    let started = tokio::time::Instant::now();
    let mut next_log = started + NODE_WAIT_LOG;
    loop {
        if let Ok(Some(status)) = child.try_wait() {
            return Err(format!("Node exited during start-up ({status})"));
        }
        let request = Request::get("/api/health")
            .header(header::HOST, "localhost")
            .body(body::empty())
            .map_err(|e| e.to_string())?;
        if let Ok(response) = send(upstream, request).await
            && response.status() == StatusCode::OK
        {
            return Ok(());
        }
        let now = tokio::time::Instant::now();
        if now >= next_log {
            log(
                serde_json::json!({ "event": "front_waiting_for_node", "seconds": (now - started).as_secs() }),
            );
            next_log = now + NODE_WAIT_LOG;
        }
        tokio::time::sleep(Duration::from_millis(100)).await;
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn headers(pairs: &[(&'static str, &'static str)]) -> HeaderMap {
        let mut map = HeaderMap::new();
        for (name, value) in pairs {
            map.append(
                HeaderName::from_static(name),
                HeaderValue::from_static(value),
            );
        }
        map
    }

    #[test]
    fn hop_by_hop_headers_are_not_forwarded() {
        let mut map = headers(&[
            ("connection", "keep-alive, x-private-hop"),
            ("keep-alive", "timeout=5"),
            ("x-private-hop", "1"),
            ("transfer-encoding", "chunked"),
            ("authorization", "Bearer abc"),
            ("x-forwarded-for", "203.0.113.9"),
        ]);
        strip_hop_by_hop(&mut map);
        let mut left: Vec<&str> = map.keys().map(|k| k.as_str()).collect();
        left.sort_unstable();
        assert_eq!(left, ["authorization", "x-forwarded-for"]);
    }

    #[test]
    fn a_client_cannot_choose_its_address() {
        let mut map = headers(&[
            ("x-portalcast-front", "guess"),
            ("x-portalcast-peer", "10.0.0.1"),
        ]);
        let token = HeaderValue::from_static("t0ken");
        upstream_headers(&mut map, &token, "203.0.113.9".parse().unwrap(), None);
        assert_eq!(map.get_all("x-portalcast-front").iter().count(), 1);
        assert_eq!(map["x-portalcast-front"], "t0ken");
        assert_eq!(map.get_all("x-portalcast-peer").iter().count(), 1);
        assert_eq!(map["x-portalcast-peer"], "203.0.113.9");
    }

    #[test]
    fn websocket_upgrades_are_kept() {
        let mut map = headers(&[
            ("connection", "keep-alive, Upgrade"),
            ("upgrade", "websocket"),
        ]);
        let upgrade = upgrade_of(&map);
        assert_eq!(
            upgrade.as_ref().map(|v| v.as_bytes()),
            Some(&b"websocket"[..])
        );
        upstream_headers(
            &mut map,
            &HeaderValue::from_static("t"),
            "::1".parse().unwrap(),
            upgrade,
        );
        assert_eq!(map["connection"], "upgrade");
        assert_eq!(map["upgrade"], "websocket");
    }

    #[test]
    fn mapped_ipv4_peers_read_as_ipv4() {
        let ip: IpAddr = "::ffff:192.168.1.20".parse().unwrap();
        assert_eq!(ip.to_canonical().to_string(), "192.168.1.20");
    }
}
