//! Requests out of the server (Google's keys, the owner's Jellyfin): HTTP/1.1 over TCP, or
//! TLS (rustls, the system's CA certificates). As Node's fetch is used there: a redirect is an
//! error (`redirect: "error"`), and the whole exchange has a time limit.
//!
//! Without Node, `NODE_EXTRA_CA_CERTS` adds the certificates of a file to the system's, for every connection out of
//! the server.

use crate::outbound_way::{By, EXTRA_CERTIFICATES, Proxy, Ways, Wire};
use http_body_util::BodyExt;
use rustls::pki_types::{CertificateDer, pem::PemObject};
use std::sync::{Arc, OnceLock};
use std::time::Duration;

pub struct Answer {
    pub status: u16,
    pub headers: hyper::HeaderMap,
    pub body: bytes::Bytes,
}

/// ring, as Coplan's server: rustls 0.23.48 deprecates it for lacking post-quantum key exchange, which protects secrecy.
/// Google's keys are public and a Jellyfin sign-in is usually on the owner's own network; aws-lc would add a C/CMake
/// build.
#[expect(deprecated)]
pub fn crypto() -> Arc<rustls::crypto::CryptoProvider> {
    Arc::new(rustls::crypto::ring::default_provider())
}

/// The largest file of certificates that is read.
const CERTIFICATES_MAX: u64 = 8 * 1024 * 1024;

/// Adds the certificates of the file at `path`. Err: what is wrong with it; those that could be read count.
fn add_from(roots: &mut rustls::RootCertStore, path: &std::path::Path) -> Result<(), String> {
    use std::io::Read;
    let mut text = Vec::new();
    let file = std::fs::File::open(path).map_err(|e| e.kind().to_string())?;
    let read = file.take(CERTIFICATES_MAX).read_to_end(&mut text);
    read.map_err(|e| e.kind().to_string())?;
    let (mut good, mut bad) = (0, 0);
    for certificate in CertificateDer::pem_slice_iter(&text) {
        match certificate.map(|certificate| roots.add(certificate)) {
            Ok(Ok(())) => good += 1,
            _ => bad += 1,
        }
    }
    match (good, bad) {
        (0, 0) => Err("no certificate in it (PEM)".into()),
        (_, 0) => Ok(()),
        (good, bad) => Err(format!(
            "{bad} of {} certificates cannot be used",
            good + bad
        )),
    }
}

/// The file `NODE_EXTRA_CA_CERTS` names, followed as Node follows it: one that cannot be read is said once, and the server
/// goes on with the system's certificates.
fn add_extra(roots: &mut rustls::RootCertStore) {
    let path = std::env::var_os(EXTRA_CERTIFICATES).filter(|path| !path.is_empty());
    let Some(path) = path.filter(|_| crate::env_file::is_alone()) else {
        return;
    };
    if let Err(why) = add_from(roots, path.as_ref()) {
        crate::log(serde_json::json!({
            "event": "extra_certificates", "variable": EXTRA_CERTIFICATES, "error": why,
        }));
    }
}

pub fn tls_config() -> Option<Arc<rustls::ClientConfig>> {
    static CONFIG: OnceLock<Option<Arc<rustls::ClientConfig>>> = OnceLock::new();
    CONFIG
        .get_or_init(|| {
            let mut roots = rustls::RootCertStore::empty();
            for cert in rustls_native_certs::load_native_certs().certs {
                let _ = roots.add(cert);
            }
            add_extra(&mut roots);
            if roots.is_empty() {
                crate::log(serde_json::json!({ "event": "tls_no_root_certificates" }));
                return None;
            }
            let config = rustls::ClientConfig::builder_with_provider(crypto())
                .with_safe_default_protocol_versions()
                .ok()?
                .with_root_certificates(roots)
                .with_no_client_auth();
            Some(Arc::new(config))
        })
        .clone()
}

async fn exchange(
    by: By,
    url: &url::Url,
    method: hyper::Method,
    headers: &[(&str, &str)],
    body: Option<String>,
    max_body: usize,
) -> Result<Answer, String> {
    let https = match url.scheme() {
        "http" => false,
        "https" => true,
        other => return Err(format!("scheme {other}")),
    };
    if !url.username().is_empty() || url.password().is_some() {
        return Err("credentials in the address".into());
    }
    let host = url.host_str().ok_or("no host")?;
    let port = url.port_or_known_default().ok_or("no port")?;
    let name = crate::upstream::host_key(host);
    let way = Ways::here().to(by, https, &name, port);
    let wire: Box<dyn Wire> = match &way {
        Some(proxy) => {
            let target = https.then_some((name.as_str(), port));
            proxy.open(target).await.map_err(|e| e.to_string())?
        }
        None => {
            let tcp = tokio::net::TcpStream::connect(format!("{host}:{port}"))
                .await
                .map_err(|e| e.to_string())?;
            let _ = tcp.set_nodelay(true);
            Box::new(tcp)
        }
    };
    // The proxy reads what goes to an http address itself.
    let reader = way.as_deref().filter(|_| !https);
    let authority = match url.port() {
        Some(p) => format!("{host}:{p}"),
        None => host.to_string(),
    };
    let target = match url.query() {
        Some(q) => format!("{}?{q}", url.path()),
        None => url.path().to_string(),
    };
    let target = match reader {
        Some(_) => format!("http://{authority}{target}"),
        None => target,
    };
    let mut request = hyper::Request::builder()
        .method(method)
        .uri(target)
        .header(hyper::header::HOST, authority);
    for (name, value) in headers {
        request = request.header(*name, *value);
    }
    if let Some(account) = reader.and_then(Proxy::authorization) {
        request = request.header(hyper::header::PROXY_AUTHORIZATION, account);
    }
    let request = request
        .body(http_body_util::Full::new(bytes::Bytes::from(
            body.unwrap_or_default(),
        )))
        .map_err(|e| e.to_string())?;
    let response = if https {
        let config = tls_config().ok_or("no root certificates")?;
        let name = rustls::pki_types::ServerName::try_from(
            host.trim_start_matches('[')
                .trim_end_matches(']')
                .to_string(),
        )
        .map_err(|e| e.to_string())?;
        let tls = tokio_rustls::TlsConnector::from(config)
            .connect(name, wire)
            .await
            .map_err(|e| e.to_string())?;
        send(hyper_util::rt::TokioIo::new(tls), request).await?
    } else {
        send(hyper_util::rt::TokioIo::new(wire), request).await?
    };
    let status = response.status().as_u16();
    if reader.is_some() && status == 407 {
        return Err(crate::outbound_way::refused(status).to_string());
    }
    if (300..400).contains(&status) {
        return Err(format!("redirected ({status})"));
    }
    let headers = response.headers().clone();
    let body = http_body_util::Limited::new(response.into_body(), max_body)
        .collect()
        .await
        .map_err(|e| e.to_string())?
        .to_bytes();
    Ok(Answer {
        status,
        headers,
        body,
    })
}

async fn send<T>(
    io: hyper_util::rt::TokioIo<T>,
    request: hyper::Request<http_body_util::Full<bytes::Bytes>>,
) -> Result<hyper::Response<hyper::body::Incoming>, String>
where
    T: tokio::io::AsyncRead + tokio::io::AsyncWrite + Unpin + Send + 'static,
{
    let (mut sender, connection) = hyper::client::conn::http1::handshake(io)
        .await
        .map_err(|e| e.to_string())?;
    tokio::spawn(connection);
    sender
        .send_request(request)
        .await
        .map_err(|e| e.to_string())
}

/// One request; `by`: how Node asks for the same. Err for no answer in time, a redirect, or a body over `max_body`.
pub async fn request(
    by: By,
    url: &str,
    method: hyper::Method,
    headers: &[(&str, &str)],
    body: Option<String>,
    limit: Duration,
    max_body: usize,
) -> Result<Answer, String> {
    let url = url::Url::parse(url).map_err(|e| e.to_string())?;
    tokio::time::timeout(limit, exchange(by, &url, method, headers, body, max_body))
        .await
        .map_err(|_| format!("no answer within {} s", limit.as_secs()))?
}

#[cfg(test)]
mod tests {
    use super::*;
    use portalcast_base::testing::{TempFolder, certificate, pem};

    #[test]
    fn certificates_of_a_file_are_added() {
        let folder = TempFolder::new("extra-certificates");
        let path = folder.0.join("ca.pem");
        let mut roots = rustls::RootCertStore::empty();
        let mut add = |text: &str| {
            std::fs::write(&path, text).unwrap();
            (add_from(&mut roots, &path), roots.len())
        };
        let one = || pem("CERTIFICATE", &certificate().0);
        assert_eq!(add(&format!("a comment\n{}{}", one(), one())), (Ok(()), 2));
        let none = Err("no certificate in it (PEM)".to_string());
        assert_eq!(add("nothing"), (none, 2));
        // What can be read of a bad file counts.
        let broken = format!("{}{}", one(), pem("CERTIFICATE", b"not one"));
        let said = Err("1 of 2 certificates cannot be used".to_string());
        assert_eq!(add(&broken), (said, 3));
        assert!(add_from(&mut roots, &folder.0.join("none.pem")).is_err());
    }
}
