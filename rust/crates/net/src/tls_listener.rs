//! HTTPS on the public port, with the certificate of `TLS_CERT_PATH` and the key of `TLS_KEY_PATH` (PEM; the key as PKCS8,
//! PKCS1 or SEC1, without a password). What comes out of `Tls::accept` is a connection like any other: the client's
//! address, WebSockets and relays are front.rs's, as over HTTP.
//!
//! - **At the start** a file that cannot be used is an error, which names the variable and never what is in the file.
//! - **A renewed certificate** needs no restart: both files are looked at once a minute. A pair that does not belong
//!   together, or is only half written, is not taken: the one before stays, with one line in the log.
//! - TLS 1.2 and 1.3, HTTP/1.1.
//! - **A handshake** has ten seconds. Of those under way there are at most `PER_NETWORK` from one address (IPv6: one /64)
//!   and `IN_ALL` together. With no room left in all, those older than `OLD` end first; one more than that ends the
//!   oldest of whoever has the most. So a flood ends its own, and a client
//!   that is done in a moment gets through.
//! - Plain HTTP on this port is answered with a short 400.

use rustls::pki_types::pem::{self, PemObject};
use rustls::pki_types::{CertificateDer, PrivateKeyDer};
use rustls::{InconsistentKeys, ServerConfig};
use sha2::{Digest, Sha256};
use std::collections::{HashMap, VecDeque};
use std::io::Read;
use std::net::{IpAddr, Ipv6Addr};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex, MutexGuard, PoisonError, RwLock};
use std::time::{Duration, Instant};
use tokio::io::{AsyncReadExt, AsyncWriteExt};
use tokio::net::TcpStream;
use tokio::sync::oneshot;
use tokio::time::timeout;
use tokio_rustls::TlsAcceptor;
use tokio_rustls::server::TlsStream;

pub const CERTIFICATE: &str = "TLS_CERT_PATH";
pub const KEY: &str = "TLS_KEY_PATH";

const LOOK: Duration = Duration::from_secs(60);
const HANDSHAKE: Duration = Duration::from_secs(10);
/// Behind a router or another proxy many people have one address.
const PER_NETWORK: usize = 32;
/// Each may hold some 64 KB: 16 MB at the worst.
const IN_ALL: usize = 256;
/// A client that means it is done sooner, also from far away.
const OLD: Duration = Duration::from_secs(2);
/// A chain of certificates is a few KB.
const FILE_MAX: u64 = 1024 * 1024;
/// The first byte of a TLS connection: a handshake record.
const TLS_RECORD: u8 = 0x16;
const PLAIN: &[u8] = b"HTTP/1.1 400 Bad Request\r\nContent-Type: text/plain; charset=utf-8\r\nContent-Length: 29\r\nConnection: close\r\n\r\nThis port answers over HTTPS\n";

static IS_HTTPS: AtomicBool = AtomicBool::new(false);

/// This server answers over HTTPS itself (server.ts serverProtocol). Said once, at the start.
pub fn serves_https() {
    IS_HTTPS.store(true, Ordering::Relaxed);
}

pub fn is_https() -> bool {
    IS_HTTPS.load(Ordering::Relaxed)
}

fn locked<T>(mutex: &Mutex<T>) -> MutexGuard<'_, T> {
    mutex.lock().unwrap_or_else(PoisonError::into_inner)
}

/// What a look at the files found.
#[derive(Debug, PartialEq)]
enum Look {
    Same,
    Renewed,
    /// Why the new files are not taken.
    Kept(String),
}

/// Which files these are, not what is in them. None: they could not be read.
type Seen = Option<[u8; 32]>;

pub struct Tls {
    certificate: PathBuf,
    key: PathBuf,
    config: RwLock<Arc<ServerConfig>>,
    /// The files in use, and those looked at last.
    seen: Mutex<(Seen, Seen)>,
    unfinished: Arc<Unfinished>,
    handshake: Duration,
}

impl Tls {
    pub fn at_start(certificate: &Path, key: &Path) -> Result<Arc<Tls>, String> {
        let (chain, secret) = read_both(certificate, key)?;
        let config = config_of(&chain, &secret)?;
        let seen = Some(digest(&chain, &secret));
        Ok(Arc::new(Tls {
            certificate: certificate.into(),
            key: key.into(),
            config: RwLock::new(Arc::new(config)),
            seen: Mutex::new((seen, seen)),
            unfinished: Arc::default(),
            handshake: HANDSHAKE,
        }))
    }

    /// Looks for a renewed certificate, for as long as the server runs.
    pub async fn watch(self: Arc<Self>) {
        loop {
            tokio::time::sleep(LOOK).await;
            let me = self.clone();
            let look = tokio::task::spawn_blocking(move || me.look()).await;
            match look {
                Ok(Look::Renewed) => {
                    crate::log(serde_json::json!({ "event": "certificate_renewed" }));
                }
                Ok(Look::Kept(why)) => {
                    crate::log(serde_json::json!({ "event": "certificate_not_taken", "why": why }));
                }
                Ok(Look::Same) | Err(_) => {}
            }
        }
    }

    fn look(&self) -> Look {
        let read = read_both(&self.certificate, &self.key);
        let found = read.as_ref().ok().map(|(chain, key)| digest(chain, key));
        let mut seen = locked(&self.seen);
        let (used, last) = *seen;
        seen.1 = found;
        // What was looked at before is no news, nor are the files in use when they are back.
        if found == last || (found.is_some() && found == used) {
            return Look::Same;
        }
        match read.and_then(|(chain, key)| config_of(&chain, &key)) {
            Ok(config) => {
                let mut held = self.config.write().unwrap_or_else(PoisonError::into_inner);
                *held = Arc::new(config);
                seen.0 = found;
                Look::Renewed
            }
            Err(why) => Look::Kept(why),
        }
    }

    /// The encrypted connection. None: there is none, and nothing more to do.
    pub async fn accept(&self, tcp: TcpStream, peer: IpAddr) -> Option<TlsStream<TcpStream>> {
        let (_place, pushed_out) = self.unfinished.enter(network_of(peer), Instant::now());
        tokio::select! {
            done = timeout(self.handshake, self.shake_hands(tcp)) => done.ok().flatten(),
            _ = pushed_out => None,
        }
    }

    async fn shake_hands(&self, tcp: TcpStream) -> Option<TlsStream<TcpStream>> {
        let mut first = [0_u8; 1];
        if tcp.peek(&mut first).await.ok()? == 0 {
            return None;
        }
        if first[0] != TLS_RECORD {
            // A method begins with a letter; anything else is no request.
            if first[0].is_ascii_uppercase() {
                answer_plain(tcp).await;
            }
            return None;
        }
        let acceptor = {
            let held = self.config.read().unwrap_or_else(PoisonError::into_inner);
            TlsAcceptor::from(held.clone())
        };
        acceptor.accept(tcp).await.ok()
    }
}

async fn answer_plain(mut tcp: TcpStream) {
    if tcp.write_all(PLAIN).await.is_err() || tcp.shutdown().await.is_err() {
        return;
    }
    // A connection closed with something unread is reset, and the answer may be lost with it.
    let mut away = [0_u8; 1024];
    for _ in 0..16 {
        match timeout(Duration::from_secs(1), tcp.read(&mut away)).await {
            Ok(Ok(n)) if n > 0 => {}
            _ => return,
        }
    }
}

fn read_both(certificate: &Path, key: &Path) -> Result<(Vec<u8>, Vec<u8>), String> {
    let read = |name: &str, path: &Path| {
        let mut bytes = Vec::new();
        let file = std::fs::File::open(path);
        let read = file.and_then(|file| file.take(FILE_MAX + 1).read_to_end(&mut bytes));
        read.map_err(|e| format!("the file of {name} cannot be read: {}", e.kind()))?;
        if bytes.len() as u64 > FILE_MAX {
            return Err(format!("the file of {name} is too large"));
        }
        Ok(bytes)
    };
    Ok((read(CERTIFICATE, certificate)?, read(KEY, key)?))
}

fn digest(chain: &[u8], key: &[u8]) -> [u8; 32] {
    let mut hash = Sha256::new();
    hash.update((chain.len() as u64).to_be_bytes());
    hash.update(chain);
    hash.update(key);
    hash.finalize().into()
}

/// Err: what is wrong. The parser's own words are not passed on: they quote the file.
fn config_of(chain: &[u8], key: &[u8]) -> Result<ServerConfig, String> {
    let chain: Result<Vec<_>, _> = CertificateDer::pem_slice_iter(chain).collect();
    let chain = chain.map_err(|_| format!("the file of {CERTIFICATE} is damaged or incomplete"))?;
    if chain.is_empty() {
        return Err(format!(
            "there is no certificate in the file of {CERTIFICATE} (PEM)"
        ));
    }
    let key = PrivateKeyDer::from_pem_slice(key).map_err(|error| match error {
        pem::Error::NoItemsFound => format!(
            "there is no private key in the file of {KEY} (PEM: PKCS8, PKCS1 or SEC1, without a password)"
        ),
        _ => format!("the file of {KEY} is damaged or incomplete"),
    })?;
    let config = ServerConfig::builder_with_provider(crate::http_out::crypto())
        .with_safe_default_protocol_versions()
        .map_err(|_| "TLS 1.2 and 1.3 are not there")?
        .with_no_client_auth()
        .with_single_cert(chain, key);
    let mut config = config.map_err(|error| match error {
        rustls::Error::InconsistentKeys(InconsistentKeys::KeyMismatch) => {
            format!("the key of {KEY} is not the one of the certificate of {CERTIFICATE}")
        }
        rustls::Error::InvalidCertificate(_) => {
            format!("the certificate of {CERTIFICATE} cannot be used")
        }
        _ => format!("the key of {KEY} cannot be used"),
    })?;
    config.alpn_protocols = vec![b"http/1.1".to_vec()];
    Ok(config)
}

/// Whom handshakes are counted for: one line of the internet has a whole /64 of IPv6 addresses.
fn network_of(peer: IpAddr) -> IpAddr {
    match peer.to_canonical() {
        IpAddr::V6(six) => {
            let network = u128::from(six) >> 64 << 64;
            IpAddr::V6(Ipv6Addr::from(network))
        }
        four => four,
    }
}

/// A handshake under way.
struct Entry {
    id: u64,
    network: IpAddr,
    since: Instant,
    /// Dropped, it ends the handshake.
    _end: oneshot::Sender<()>,
}

/// The handshakes under way, the oldest first.
#[derive(Default)]
struct Unfinished(Mutex<(u64, VecDeque<Entry>)>);

/// Given back when the handshake ends, however it does.
struct Place {
    all: Arc<Unfinished>,
    id: u64,
}

impl Drop for Place {
    fn drop(&mut self) {
        let mut all = locked(&self.all.0);
        // Gone already when it was pushed out.
        if let Some(at) = all.1.iter().position(|entry| entry.id == self.id) {
            all.1.remove(at);
        }
    }
}

impl Unfinished {
    /// A place, and what ends when another needs it more.
    fn enter(self: &Arc<Self>, network: IpAddr, now: Instant) -> (Place, oneshot::Receiver<()>) {
        let (end, ended) = oneshot::channel();
        let mut all = locked(&self.0);
        let (next, list) = &mut *all;
        if list.len() >= IN_ALL {
            list.retain(|entry| now.saturating_duration_since(entry.since) <= OLD);
        }
        let own = list.iter().filter(|entry| entry.network == network).count();
        let who = if own >= PER_NETWORK {
            Some(network)
        } else if list.len() >= IN_ALL {
            greediest(list)
        } else {
            None
        };
        if let Some(at) = who.and_then(|who| list.iter().position(|entry| entry.network == who)) {
            list.remove(at);
        }
        let id = *next;
        *next += 1;
        list.push_back(Entry {
            id,
            network,
            since: now,
            _end: end,
        });
        let place = Place {
            all: self.clone(),
            id,
        };
        (place, ended)
    }
}

/// The network with the most of them; of several, the one that has waited longest.
fn greediest(list: &VecDeque<Entry>) -> Option<IpAddr> {
    let mut counts: HashMap<IpAddr, usize> = HashMap::new();
    for entry in list {
        *counts.entry(entry.network).or_default() += 1;
    }
    let most = counts.values().max().copied()?;
    let mut networks = list.iter().map(|entry| entry.network);
    networks.find(|network| counts.get(network) == Some(&most))
}

#[cfg(test)]
#[path = "tls_listener_tests.rs"]
mod tests;
