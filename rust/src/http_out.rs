//! Requests out of the server (Google's keys, the owner's Jellyfin): HTTP/1.1 over TCP, or
//! TLS (rustls, the system's CA certificates). As Node's fetch is used there: a redirect is an
//! error (`redirect: "error"`), and the whole exchange has a time limit.

use http_body_util::BodyExt;
use std::sync::{Arc, OnceLock};
use std::time::Duration;

pub struct Answer {
    pub status: u16,
    pub headers: hyper::HeaderMap,
    pub body: bytes::Bytes,
}

pub fn tls_config() -> Option<Arc<rustls::ClientConfig>> {
    static CONFIG: OnceLock<Option<Arc<rustls::ClientConfig>>> = OnceLock::new();
    CONFIG
        .get_or_init(|| {
            let mut roots = rustls::RootCertStore::empty();
            for cert in rustls_native_certs::load_native_certs().certs {
                let _ = roots.add(cert);
            }
            if roots.is_empty() {
                crate::front::log(serde_json::json!({ "event": "tls_no_root_certificates" }));
                return None;
            }
            // ring, as Coplan's server: rustls 0.23.48 deprecates it for lacking post-quantum key
            // exchange, which protects secrecy. Google's keys are public and a Jellyfin sign-in
            // is usually on the owner's own network; aws-lc would add a C/CMake build.
            #[expect(deprecated)]
            let provider = rustls::crypto::ring::default_provider();
            let config = rustls::ClientConfig::builder_with_provider(Arc::new(provider))
                .with_safe_default_protocol_versions()
                .ok()?
                .with_root_certificates(roots)
                .with_no_client_auth();
            Some(Arc::new(config))
        })
        .clone()
}

async fn exchange(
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
    let tcp = tokio::net::TcpStream::connect(format!("{host}:{port}"))
        .await
        .map_err(|e| e.to_string())?;
    let _ = tcp.set_nodelay(true);
    let authority = match url.port() {
        Some(p) => format!("{host}:{p}"),
        None => host.to_string(),
    };
    let target = match url.query() {
        Some(q) => format!("{}?{q}", url.path()),
        None => url.path().to_string(),
    };
    let mut request = hyper::Request::builder()
        .method(method)
        .uri(target)
        .header(hyper::header::HOST, authority);
    for (name, value) in headers {
        request = request.header(*name, *value);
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
            .connect(name, tcp)
            .await
            .map_err(|e| e.to_string())?;
        send(hyper_util::rt::TokioIo::new(tls), request).await?
    } else {
        send(hyper_util::rt::TokioIo::new(tcp), request).await?
    };
    let status = response.status().as_u16();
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

/// One request; Err for no answer in time, a redirect, or a body over `max_body`.
pub async fn request(
    url: &str,
    method: hyper::Method,
    headers: &[(&str, &str)],
    body: Option<String>,
    limit: Duration,
    max_body: usize,
) -> Result<Answer, String> {
    let url = url::Url::parse(url).map_err(|e| e.to_string())?;
    tokio::time::timeout(limit, exchange(&url, method, headers, body, max_body))
        .await
        .map_err(|_| format!("no answer within {} s", limit.as_secs()))?
}
