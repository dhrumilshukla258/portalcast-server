//! API answers made here instead of by Node, wrapped as hapi wraps a JSON answer of an /api
//! route (rust/tests/cases/api-envelope.json is recorded from it): the server's CORS settings,
//! the security headers, compression for 1 KiB and more, and the answer stamp.
//!
//! The answer stamp is what infra/httpCaching.ts puts on every /api answer: `X-IPTV` and, with
//! the in-memory catalog on, `X-Catalog-Version` and `X-Home-Version`. Their inputs live in
//! Node, which sends the values here whenever they change (control socket, `/answers/stamp`;
//! it looks every second). Only the signed-out Home version is known here, so the front door
//! answers only callers without a valid token. Until Node has sent a stamp, it answers nothing.

use crate::body::{self, Body};
use crate::web_app::{EXPOSED, Encoding, MIN_COMPRESS, accept_encoding, compress};
use http_body_util::{BodyExt, Full};
use hyper::header::{self, HeaderMap, HeaderValue};
use hyper::{Method, Response, StatusCode};
use std::sync::RwLock;

#[derive(Clone, Debug, Default, PartialEq)]
pub struct Stamp {
    pub iptv: String,
    pub catalog_version: Option<String>,
    /// The Home version for a caller without a valid token.
    pub home_version: Option<String>,
    /// A signed-in caller's Home version in parts (answerVersion.ts homeAnswerParts):
    /// `head + own[userId] (0 when absent) + tail`. None: home_version for them too.
    pub viewers: Option<Viewers>,
    /// The active provider is a Stalker portal (config/server.ts isPortal); None from a Node
    /// that does not send it.
    pub is_portal: Option<bool>,
    /// The Live TV groups the active profile's config lists (config/server.ts initialConfig
    /// `groups`; empty: all); None from a Node that does not send it.
    pub channel_groups: Option<Vec<serde_json::Value>>,
    /// The title word changes title cleaning uses (content/titleClean.ts; Some(None): the
    /// defaults); None from a Node that does not send them, or when Rust cannot apply them
    /// exactly.
    pub title_words: Option<Option<crate::title_clean::Edits>>,
    /// Per canonical channel, the logo before the origin is applied (content/channels.ts
    /// channelStampState): a value starting with `=` is final as written (a TMDB logo, which
    /// channelLogo returns untouched, after the `=`); any other is channelLogoPath's result: an
    /// absolute URL goes through proxied_image_url(.., origin), a path is used as it is. A
    /// channel without a logo is absent. None from a Node that does not send it.
    pub channel_logos: Option<std::collections::HashMap<String, String>>,
    /// Node's part of the Home versions (home_version.rs), added to this side's; None from a Node
    /// that does not send it: the versions above are whole then.
    pub home_parts: Option<crate::home_version::HomeParts>,
    /// The channels isLiveChannel says are live now; None from a Node that does not send it.
    pub live_channels: Option<Vec<String>>,
    /// The provider's address as images are fetched from it (upstream.rs); None from a Node that
    /// does not send it: images stay with Node.
    pub upstream: Option<std::sync::Arc<crate::upstream::Facts>>,
    /// The portal's path (config/server.ts contextPath); None from a Node that does not send it: the
    /// channel list stays with Node.
    pub context_path: Option<String>,
    /// What the small routes answer from (small_routes.rs); None from a Node that does not send it:
    /// they stay with Node.
    pub small: Option<crate::small_facts::Facts>,
}

#[derive(Clone, Debug, Default, PartialEq)]
pub struct Viewers {
    pub head: String,
    pub own: std::collections::HashMap<String, i64>,
    pub tail: String,
}

impl Stamp {
    /// `{"iptv": "online", "catalogVersion": "..." | null, "homeVersion": "..." | null}`.
    pub fn from_json(value: &serde_json::Value) -> Option<Stamp> {
        let text = |key: &str| {
            value
                .get(key)
                .and_then(serde_json::Value::as_str)
                .map(String::from)
        };
        let viewers = value.get("viewers").and_then(|v| {
            Some(Viewers {
                head: v.get("head")?.as_str()?.to_string(),
                own: v
                    .get("own")?
                    .as_object()?
                    .iter()
                    .map(|(k, n)| Some((k.clone(), n.as_i64()?)))
                    .collect::<Option<_>>()?,
                tail: v.get("tail")?.as_str()?.to_string(),
            })
        });
        Some(Stamp {
            iptv: text("iptv")?,
            catalog_version: text("catalogVersion"),
            home_version: text("homeVersion"),
            viewers,
            is_portal: value.get("isPortal").and_then(serde_json::Value::as_bool),
            channel_groups: value
                .get("channelGroups")
                .and_then(serde_json::Value::as_array)
                .cloned(),
            title_words: value
                .get("titleWords")
                .and_then(crate::title_clean::Edits::from_stamp),
            channel_logos: value
                .get("channelLogos")
                .and_then(serde_json::Value::as_object)
                .and_then(|o| {
                    o.iter()
                        .map(|(k, v)| Some((k.clone(), v.as_str()?.to_string())))
                        .collect()
                }),
            context_path: text("contextPath"),
            small: value
                .get("small")
                .and_then(crate::small_facts::Facts::from_json),
            upstream: value
                .get("upstream")
                .and_then(crate::upstream::Facts::from_json)
                .map(std::sync::Arc::new),
            home_parts: value
                .get("homeParts")
                .and_then(crate::home_version::HomeParts::from_json),
            live_channels: value
                .get("liveChannels")
                .and_then(serde_json::Value::as_array)
                .and_then(|a| a.iter().map(|v| v.as_str().map(String::from)).collect()),
        })
    }

    /// The stamp as this caller's answer carries it: `user_id` is the signed-in caller's
    /// (`${userId}` of a valid token), None for a caller without one.
    pub fn for_viewer(&self, user_id: Option<&str>) -> Stamp {
        let mut stamp = self.clone();
        if let (Some(user), Some(v), Some(_)) = (user_id, &self.viewers, &self.home_version) {
            stamp.home_version = Some(format!(
                "{}{}{}",
                v.head,
                v.own.get(user).copied().unwrap_or(0),
                v.tail
            ));
        }
        stamp
    }
}

/// `Stamp::channel_logos` and `Stamp::live_channels`.
struct Logos {
    logos: std::collections::HashMap<String, String>,
    live: Vec<String>,
}

#[derive(Default)]
pub struct Stamps {
    stamp: RwLock<Option<Stamp>>,
    /// What this side wrote for viewers, which Node may not have counted yet.
    pub counters: std::sync::Arc<crate::home_version::HomeCounters>,
    /// The channels' logos, when this side reads them: in place of Node's.
    logos: RwLock<Option<Logos>>,
}

impl Stamps {
    pub fn set(&self, stamp: Stamp) {
        *self.stamp.write().unwrap_or_else(|e| e.into_inner()) = Some(stamp);
    }
    /// The channels' logos and which channels Live TV has, from now on in place of Node's.
    pub fn set_logos(&self, logos: std::collections::HashMap<String, String>, live: Vec<String>) {
        let logos = Logos { logos, live };
        *self.logos.write().unwrap_or_else(|e| e.into_inner()) = Some(logos);
    }
    /// The stamp as it is now: Node's, with the Home versions both sides' writes make.
    pub fn get(&self) -> Option<Stamp> {
        let mut stamp = self
            .stamp
            .read()
            .unwrap_or_else(|e| e.into_inner())
            .clone()?;
        let logos = self.logos.read().unwrap_or_else(|e| e.into_inner());
        if let Some(here) = logos.as_ref() {
            stamp.channel_logos = Some(here.logos.clone());
            stamp.live_channels = Some(here.live.clone());
        }
        drop(logos);
        self.count_own(&mut stamp);
        Some(stamp)
    }

    /// `get` with only what every answer carries and `upstream`: images are asked for by the
    /// hundred, and the rest (logos, channels, title words) is large.
    pub fn envelope(&self) -> Option<Stamp> {
        let held = self.stamp.read().unwrap_or_else(|e| e.into_inner());
        let from = held.as_ref()?;
        let mut stamp = Stamp {
            iptv: from.iptv.clone(),
            catalog_version: from.catalog_version.clone(),
            home_version: from.home_version.clone(),
            viewers: from.viewers.clone(),
            home_parts: from.home_parts.clone(),
            upstream: from.upstream.clone(),
            is_portal: from.is_portal,
            ..Stamp::default()
        };
        drop(held);
        self.count_own(&mut stamp);
        Some(stamp)
    }

    /// The Home versions with this side's writes.
    fn count_own(&self, stamp: &mut Stamp) {
        if let (Some(catalog), Some(_), Some(parts)) = (
            &stamp.catalog_version,
            &stamp.home_version,
            &stamp.home_parts,
        ) {
            let (everyone, viewers) = self.counters.versions(catalog, parts);
            stamp.home_version = Some(everyone);
            stamp.viewers = viewers;
        }
    }
}

/// What the envelope depends on in the request.
pub struct Asked<'a> {
    pub method: &'a Method,
    pub headers: &'a HeaderMap,
    /// Strict-Transport-Security is sent (src/infra/clientIp.ts isSecureRequest).
    pub secure: bool,
}

/// A JSON answer as hapi sends it. `json` is the body as JSON.stringify writes it.
pub fn answer(
    asked: &Asked,
    stamp: Option<&Stamp>,
    status: StatusCode,
    json: String,
) -> Response<Body> {
    let bytes = json.into_bytes();
    let negotiates = bytes.len() >= MIN_COMPRESS;
    // hapi sends the plain bytes when nothing acceptable is offered.
    let encoding = if negotiates {
        accept_encoding(
            asked
                .headers
                .get(header::ACCEPT_ENCODING)
                .and_then(|v| v.to_str().ok()),
        )
        .unwrap_or(Encoding::Identity)
    } else {
        Encoding::Identity
    };
    let mut response = Response::new(body::empty());
    *response.status_mut() = status;
    let h = response.headers_mut();
    let mut set = |name: &'static str, value: &str| {
        if let Ok(v) = HeaderValue::from_str(value) {
            h.insert(name, v);
        }
    };
    set("content-type", "application/json; charset=utf-8");
    set("cache-control", "no-cache");
    set(
        "vary",
        if negotiates {
            "origin,accept-encoding"
        } else {
            "origin"
        },
    );
    if let Some(origin) = asked
        .headers
        .get(header::ORIGIN)
        .and_then(|v| v.to_str().ok())
    {
        set("access-control-allow-origin", origin);
    }
    set("access-control-expose-headers", EXPOSED);
    // hapi offers ranges on a plain GET 200, not on a compressed one.
    if *asked.method == Method::GET && status == StatusCode::OK && encoding == Encoding::Identity {
        set("accept-ranges", "bytes");
    }
    set("x-content-type-options", "nosniff");
    set("referrer-policy", "strict-origin-when-cross-origin");
    set(
        "permissions-policy",
        "camera=(), microphone=(), geolocation=(), payment=()",
    );
    if asked.secure {
        set(
            "strict-transport-security",
            "max-age=15552000; includeSubDomains",
        );
    }
    if let Some(stamp) = stamp {
        set("x-iptv", &stamp.iptv);
        if let Some(v) = &stamp.catalog_version {
            set("x-catalog-version", v);
        }
        if let Some(v) = &stamp.home_version {
            set("x-home-version", v);
        }
    }
    let sent = compress(&bytes, encoding);
    if encoding != Encoding::Identity {
        set("content-encoding", encoding.name());
    }
    set("content-length", &sent.len().to_string());
    *response.body_mut() = Full::new(sent)
        .map_err(|never| match never {})
        .boxed_unsync();
    response
}

/// hapi's `h.redirect(place)`.
pub fn moved(asked: &Asked, stamp: Option<&Stamp>, place: &str) -> Response<Body> {
    let mut response = answer(asked, stamp, StatusCode::FOUND, String::new());
    let headers = response.headers_mut();
    let kind = HeaderValue::from_static("text/html; charset=utf-8");
    headers.insert(header::CONTENT_TYPE, kind);
    if let Ok(place) = HeaderValue::from_str(place) {
        headers.insert(header::LOCATION, place);
    }
    response
}

/// What a browser may send from another page without more ado (hapi's `cors.headers`, and `origin`).
const MAY_SEND: [&str; 5] = [
    "accept",
    "authorization",
    "content-type",
    "if-none-match",
    "origin",
];

/// hapi's answer to a browser that asks first (OPTIONS) whether it may send its request from another page. For any
/// path: whether there is such a route the request itself learns (a 404 here would hide that from the app).
pub fn preflight(asked: &Asked, stamp: Option<&Stamp>) -> Response<Body> {
    let of = |name: &str| {
        let value = asked.headers.get(name).and_then(|v| v.to_str().ok());
        value.filter(|v| !v.is_empty())
    };
    let missing = |what: &str| {
        let fields = [
            ("statusCode", Some(404.into())),
            ("error", Some("Not Found".into())),
            ("message", Some(what.into())),
        ];
        (StatusCode::NOT_FOUND, object(&fields))
    };
    let method = of("access-control-request-method");
    let is_route = |method: &str| {
        let known = ["GET", "HEAD", "POST", "PUT", "DELETE"];
        known.iter().any(|one| one.eq_ignore_ascii_case(method))
    };
    let may_send = of("access-control-request-headers").is_none_or(|names| {
        let mut seen = std::collections::HashSet::new();
        names
            .to_ascii_lowercase()
            .split(',')
            .map(str::trim)
            .all(|name| MAY_SEND.contains(&name) && seen.insert(name.to_string()))
    });
    let refused = match method {
        None => Some(missing(
            "CORS error: Missing Access-Control-Request-Method header",
        )),
        Some(method) if !is_route(method) => Some(missing("Not Found")),
        Some(_) if of("origin").is_none() => Some(missing("CORS error: Missing Origin header")),
        Some(_) if !may_send => {
            let why = "CORS error: Some headers are not allowed";
            Some((StatusCode::OK, object(&[("message", Some(why.into()))])))
        }
        Some(_) => None,
    };
    let is_allowed = refused.is_none();
    let (status, json) = refused.unwrap_or((StatusCode::OK, String::new()));
    let mut response = answer(asked, stamp, status, json);
    let headers = response.headers_mut();
    // hapi's own route for this has no CORS settings: it sends only what is said below.
    headers.remove(header::VARY);
    if !is_allowed {
        headers.remove(header::ACCESS_CONTROL_ALLOW_ORIGIN);
        headers.remove(header::ACCESS_CONTROL_EXPOSE_HEADERS);
        return response;
    }
    headers.remove(header::CONTENT_TYPE);
    if let Some(method) = method.and_then(|method| HeaderValue::from_str(method).ok()) {
        headers.insert(header::ACCESS_CONTROL_ALLOW_METHODS, method);
    }
    headers.insert(
        header::ACCESS_CONTROL_ALLOW_HEADERS,
        HeaderValue::from_static("Accept,Authorization,Content-Type,If-None-Match"),
    );
    headers.insert(
        header::ACCESS_CONTROL_MAX_AGE,
        HeaderValue::from_static("86400"),
    );
    response
}

/// How long an app may keep a cached answer.
#[derive(Clone, Copy, Debug, PartialEq)]
pub enum Keep {
    /// The route's own time (httpCaching.ts RULES).
    Seconds(u32),
    /// Asked for at the current catalog version: the address changes with the answer.
    Year,
}

/// A 200 JSON answer of a route Node caches (src/infra/httpCaching.ts RULES), as Node sends it
/// (rust/tests/cases/http-caching.json is recorded from it): a weak ETag of the body,
/// `private, max-age=N, must-revalidate` (or a year) and `Vary: Authorization`; an If-None-Match that
/// names the ETag (or `*`) gets a 304 with no body, which carries only these, CORS and X-IPTV.
pub fn cached(asked: &Asked, stamp: Option<&Stamp>, json: String, keep: Keep) -> Response<Body> {
    use sha1::{Digest, Sha1};
    let hash = Sha1::digest(json.as_bytes());
    let etag = format!("W/\"{}\"", &crate::secret::b64url(&hash)[..22]);
    let cache_control = match keep {
        Keep::Seconds(n) => format!("private, max-age={n}, must-revalidate"),
        Keep::Year => "private, max-age=31536000, immutable".to_string(),
    };
    let matches = asked
        .headers
        .get(header::IF_NONE_MATCH)
        .and_then(|v| v.to_str().ok())
        .is_some_and(|v| v.split(',').any(|t| t.trim() == etag || t.trim() == "*"));
    if !matches {
        let mut response = answer(asked, stamp, StatusCode::OK, json);
        let h = response.headers_mut();
        let vary = h
            .get(header::VARY)
            .and_then(|v| v.to_str().ok())
            .map_or("Authorization".to_string(), |v| {
                format!("Authorization,{v}")
            });
        for (name, value) in [
            ("etag", &etag),
            ("cache-control", &cache_control),
            ("vary", &vary),
        ] {
            if let Ok(v) = HeaderValue::from_str(value) {
                h.insert(name, v);
            }
        }
        return response;
    }
    let mut response = Response::new(body::empty());
    *response.status_mut() = StatusCode::NOT_MODIFIED;
    let h = response.headers_mut();
    let mut set = |name: &'static str, value: &str| {
        if let Ok(v) = HeaderValue::from_str(value) {
            h.insert(name, v);
        }
    };
    set("etag", &etag);
    set("cache-control", &cache_control);
    set("vary", "Authorization,origin,accept-encoding");
    if let Some(origin) = asked
        .headers
        .get(header::ORIGIN)
        .and_then(|v| v.to_str().ok())
    {
        set("access-control-allow-origin", origin);
    }
    set("access-control-expose-headers", EXPOSED);
    if let Some(stamp) = stamp {
        set("x-iptv", &stamp.iptv);
    }
    response
}

/// A 200 JSON answer whose route sets its own ETag (Home), as hapi sends it
/// (rust/tests/cases/own-etag.json): a strong tag of the body with the encoding in it, and a 304
/// for an If-None-Match that names it with any encoding, or weakly without one.
pub fn tagged(asked: &Asked, stamp: Option<&Stamp>, json: String, year: bool) -> Response<Body> {
    use sha1::{Digest, Sha1};
    let base = crate::secret::b64url(&Sha1::digest(json.as_bytes()))[..22].to_string();
    let header_text = |name| asked.headers.get(name).and_then(|v| v.to_str().ok());
    let mut matched = None;
    for tag in header_text(header::IF_NONE_MATCH)
        .unwrap_or("")
        .split(',')
        .map(str::trim)
    {
        let strong = ["", "-gzip", "-deflate"]
            .iter()
            .any(|e| tag == format!("\"{base}{e}\""));
        if strong || tag == format!("W/\"{base}\"") {
            matched = Some(if strong { "" } else { "W/" });
            break;
        }
    }
    let mut response = answer(asked, stamp, StatusCode::OK, json);
    let encoding = if matched.is_some() {
        // hapi names the encoding it would have used, whatever the body's size.
        accept_encoding(header_text(header::ACCEPT_ENCODING)).unwrap_or(Encoding::Identity)
    } else {
        match response.headers().get(header::CONTENT_ENCODING) {
            Some(v) if v == "gzip" => Encoding::Gzip,
            Some(_) => Encoding::Deflate,
            None => Encoding::Identity,
        }
    };
    let suffix = match encoding {
        Encoding::Identity => String::new(),
        e => format!("-{}", e.name()),
    };
    let h = response.headers_mut();
    let mut vary = h
        .get(header::VARY)
        .and_then(|v| v.to_str().ok())
        .unwrap_or("origin")
        .to_string();
    if matched.is_some() {
        for name in [
            header::CONTENT_LENGTH,
            header::CONTENT_ENCODING,
            header::ACCEPT_RANGES,
        ] {
            h.remove(name);
        }
        vary = "origin,accept-encoding".into();
    }
    if year {
        vary = format!("Authorization,{vary}");
        h.insert(
            header::CACHE_CONTROL,
            HeaderValue::from_static("private, max-age=31536000, immutable"),
        );
    }
    for (name, value) in [
        (header::VARY, vary),
        (
            header::ETAG,
            format!("{}\"{base}{suffix}\"", matched.unwrap_or("")),
        ),
    ] {
        if let Ok(v) = HeaderValue::from_str(&value) {
            h.insert(name, v);
        }
    }
    if matched.is_some() {
        *response.status_mut() = StatusCode::NOT_MODIFIED;
        *response.body_mut() = body::empty();
    }
    response
}

/// An object written as JSON.stringify writes it: fields in this order, `None` left out (an
/// undefined property).
pub fn object(fields: &[(&str, Option<serde_json::Value>)]) -> String {
    let mut out = String::from("{");
    for (key, value) in fields {
        let Some(value) = value else { continue };
        if out.len() > 1 {
            out.push(',');
        }
        out.push_str(&serde_json::Value::from(*key).to_string());
        out.push(':');
        out.push_str(&value.to_string());
    }
    out.push('}');
    out
}

/// `{"error": message}`, hapi's h.response({ error }) body.
pub fn error(message: &str) -> String {
    object(&[("error", Some(message.into()))])
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Every case in rust/tests/cases/api-envelope.json (hapi's own answers, gen-api-envelope.ts).
    #[test]
    fn envelopes_match_hapi() {
        let dir = portalcast_base::testing::cases();
        let data: serde_json::Value =
            serde_json::from_str(&std::fs::read_to_string(dir.join("api-envelope.json")).unwrap())
                .unwrap();
        for case in data["cases"].as_array().unwrap() {
            let request = &case["request"];
            let want = &case["answer"];
            let source = &data["answers"][request["answer"].as_str().unwrap()];
            let mut headers = HeaderMap::new();
            for (k, v) in request["headers"].as_object().unwrap() {
                headers.insert(
                    header::HeaderName::from_bytes(k.as_bytes()).unwrap(),
                    v.as_str().unwrap().parse().unwrap(),
                );
            }
            let method: Method = request["method"].as_str().unwrap().parse().unwrap();
            let asked = Asked {
                method: &method,
                headers: &headers,
                secure: false,
            };
            let status = StatusCode::from_u16(source["status"].as_u64().unwrap() as u16).unwrap();
            // JSON.stringify's text is in the recorded body; the builder is tested below.
            let json = want["body"].as_str().unwrap().to_string();
            let got = answer(&asked, None, status, json);
            assert_eq!(
                got.status().as_u16() as u64,
                want["status"].as_u64().unwrap(),
                "{case}"
            );
            let mut got_headers: std::collections::BTreeMap<String, String> = got
                .headers()
                .iter()
                .map(|(k, v)| (k.as_str().to_string(), v.to_str().unwrap().to_string()))
                .collect();
            let mut want_headers: std::collections::BTreeMap<String, String> = want["headers"]
                .as_object()
                .unwrap()
                .iter()
                .map(|(k, v)| (k.clone(), v.as_str().unwrap().to_string()))
                .collect();
            // Framing is the connection's business: hapi streams compressed answers (chunked).
            for h in [&mut got_headers, &mut want_headers] {
                h.remove("connection");
                h.remove("transfer-encoding");
                if h.contains_key("content-encoding") {
                    h.remove("content-length");
                }
            }
            assert_eq!(got_headers, want_headers, "{case}");
        }
    }

    #[test]
    fn an_app_is_sent_on_as_by_hapi() {
        let file = portalcast_base::testing::cases().join("refusals.json");
        let data = std::fs::read_to_string(file).unwrap();
        let data: serde_json::Value = serde_json::from_str(&data).unwrap();
        let mut headers = HeaderMap::new();
        let origin = HeaderValue::from_static("https://app.example.org");
        headers.insert(header::ORIGIN, origin);
        let asked = Asked {
            method: &Method::GET,
            headers: &headers,
            secure: false,
        };
        let moves = data["moves"].as_array().unwrap();
        assert_eq!(moves.len(), 5);
        for case in moves {
            let want = case["answer"]["headers"].as_object().unwrap();
            let got = moved(&asked, None, want["location"].as_str().unwrap());
            assert_eq!(got.status(), StatusCode::FOUND);
            for (name, value) in want.iter().filter(|(name, _)| *name != "connection") {
                let got = got.headers().get(name).map(|v| v.to_str().unwrap());
                assert_eq!(got, value.as_str(), "{}: {name}", case["url"]);
            }
            assert_eq!(got.headers().len() + 1, want.len(), "{}", case["url"]);
        }
    }

    #[test]
    fn a_browser_that_asks_first_is_answered_as_by_hapi() {
        let file = portalcast_base::testing::cases().join("refusals.json");
        let data = std::fs::read_to_string(file).unwrap();
        let data: serde_json::Value = serde_json::from_str(&data).unwrap();
        let stamp = Stamp {
            iptv: "online".into(),
            ..Default::default()
        };
        let mut checked = 0;
        for case in data["preflights"].as_array().unwrap() {
            let (name, want) = (&case["name"], &case["answer"]);
            let mut headers = HeaderMap::new();
            for (k, v) in case["headers"].as_object().unwrap() {
                let name = header::HeaderName::from_bytes(k.as_bytes()).unwrap();
                headers.insert(name, v.as_str().unwrap().parse().unwrap());
            }
            let asked = Asked {
                method: &Method::OPTIONS,
                headers: &headers,
                secure: false,
            };
            let got = preflight(&asked, Some(&stamp));
            if case.get("rust").is_some() {
                assert_eq!(got.status(), StatusCode::OK, "{name}");
                continue;
            }
            let status = u64::from(got.status().as_u16());
            assert_eq!(status, want["status"].as_u64().unwrap(), "{name}");
            let mut got_headers: std::collections::BTreeMap<_, _> = got
                .headers()
                .iter()
                .map(|(k, v)| (k.as_str().to_string(), v.to_str().unwrap().to_string()))
                .collect();
            assert_eq!(got_headers.remove("x-iptv").as_deref(), Some("online"));
            let mut want_headers: std::collections::BTreeMap<_, _> = want["headers"]
                .as_object()
                .unwrap()
                .iter()
                .map(|(k, v)| (k.clone(), v.as_str().unwrap().to_string()))
                .collect();
            want_headers.remove("connection");
            assert_eq!(got_headers, want_headers, "{name}");
            let body = String::from_utf8(body_bytes(got.into_body()).to_vec()).unwrap();
            assert_eq!(body, want["body"].as_str().unwrap(), "{name}");
            checked += 1;
        }
        assert!(checked >= 16, "{checked}");
    }

    /// Every case of a recording from hapi, against what `make` answers.
    fn replay(file: &str, make: impl Fn(&Asked, &Stamp, &serde_json::Value) -> Response<Body>) {
        let dir = portalcast_base::testing::cases();
        let data: serde_json::Value =
            serde_json::from_str(&std::fs::read_to_string(dir.join(file)).unwrap()).unwrap();
        let stamp = Stamp {
            iptv: "online".into(),
            ..Default::default()
        };
        for case in data["cases"].as_array().unwrap() {
            let name = case["name"].as_str().unwrap();
            let want = &case["answer"];
            let mut headers = HeaderMap::new();
            for (k, v) in case["request"].as_object().unwrap() {
                headers.insert(
                    header::HeaderName::from_bytes(k.as_bytes()).unwrap(),
                    v.as_str().unwrap().parse().unwrap(),
                );
            }
            let asked = Asked {
                method: &Method::GET,
                headers: &headers,
                secure: false,
            };
            let got = make(&asked, &stamp, case);
            assert_eq!(
                u64::from(got.status().as_u16()),
                want["status"].as_u64().unwrap(),
                "{name}"
            );
            let mut got_headers: std::collections::BTreeMap<String, String> = got
                .headers()
                .iter()
                .map(|(k, v)| (k.as_str().to_string(), v.to_str().unwrap().to_string()))
                .collect();
            let mut want_headers: std::collections::BTreeMap<String, String> = want["headers"]
                .as_object()
                .unwrap()
                .iter()
                .map(|(k, v)| (k.clone(), v.as_str().unwrap().to_string()))
                .collect();
            for h in [&mut got_headers, &mut want_headers] {
                h.remove("connection");
                h.remove("transfer-encoding");
                if h.contains_key("content-encoding") {
                    h.remove("content-length");
                }
            }
            // The stamp: X-IPTV only here (no catalog version in this stamp).
            for k in want["stamp"].as_array().unwrap() {
                want_headers.insert(k.as_str().unwrap().into(), "online".into());
            }
            assert_eq!(got_headers, want_headers, "{name}");
            let bytes = body_bytes(got.into_body());
            let mut text = String::new();
            use std::io::Read;
            match encoding_of(&want_headers) {
                Some("gzip") => flate2::read::GzDecoder::new(&bytes[..]).read_to_string(&mut text),
                Some("deflate") => {
                    flate2::read::ZlibDecoder::new(&bytes[..]).read_to_string(&mut text)
                }
                _ => (&bytes[..]).read_to_string(&mut text),
            }
            .unwrap();
            assert_eq!(text, want["body"].as_str().unwrap(), "{name}");
        }
    }

    /// Node's httpCaching.ts on hapi.
    #[test]
    fn cached_answers_match_node() {
        replay("http-caching.json", |asked, stamp, case| {
            let json = case["json"].as_str().unwrap().to_string();
            cached(asked, Some(stamp), json, Keep::Seconds(600))
        });
    }

    /// A route that sets its own ETag.
    #[test]
    fn tagged_answers_match_node() {
        replay("own-etag.json", |asked, stamp, case| {
            let json = case["json"].as_str().unwrap().to_string();
            tagged(asked, Some(stamp), json, case["year"].as_bool().unwrap())
        });
    }

    fn encoding_of(headers: &std::collections::BTreeMap<String, String>) -> Option<&str> {
        headers.get("content-encoding").map(String::as_str)
    }

    fn body_bytes(body: Body) -> Vec<u8> {
        let rt = tokio::runtime::Builder::new_current_thread()
            .build()
            .unwrap();
        rt.block_on(body.collect()).unwrap().to_bytes().to_vec()
    }

    #[test]
    fn objects_are_written_as_json_stringify_writes_them() {
        assert_eq!(
            object(&[
                ("b", Some(1.into())),
                ("a", None),
                ("c", Some(serde_json::Value::Null)),
                ("é", Some("x\u{1}\"</".into()))
            ]),
            r#"{"b":1,"c":null,"é":"x\u0001\"</"}"#
        );
        assert_eq!(object(&[]), "{}");
        assert_eq!(
            error("Missing refresh token"),
            r#"{"error":"Missing refresh token"}"#
        );
        // The recorded bodies, rebuilt.
        assert_eq!(
            object(&[
                ("name", Some("Zoë 日本 \u{1} \"q\" </script>".into())),
                ("n", Some(1.5.into())),
                ("z", Some(serde_json::Value::Null))
            ]),
            "{\"name\":\"Zoë 日本 \\u0001 \\\"q\\\" </script>\",\"n\":1.5,\"z\":null}"
        );
    }

    #[test]
    fn a_signed_in_callers_home_version_comes_from_the_parts() {
        let stamp = Stamp::from_json(&serde_json::json!({
            "iptv": "online", "catalogVersion": "b.1", "homeVersion": "b.1.9",
            "viewers": { "head": "b.1.3.", "own": { "1": 4 }, "tail": ".0.2.0.20426.1.c" },
        }))
        .unwrap();
        assert_eq!(
            stamp.for_viewer(Some("1")).home_version.as_deref(),
            Some("b.1.3.4.0.2.0.20426.1.c")
        );
        assert_eq!(
            stamp.for_viewer(Some("7")).home_version.as_deref(),
            Some("b.1.3.0.0.2.0.20426.1.c")
        );
        assert_eq!(
            stamp.for_viewer(None).home_version.as_deref(),
            Some("b.1.9")
        );
        let no_profile = Stamp::from_json(&serde_json::json!({ "iptv": "online", "catalogVersion": "b.1", "homeVersion": "b.1.9", "viewers": null })).unwrap();
        assert_eq!(
            no_profile.for_viewer(Some("1")).home_version.as_deref(),
            Some("b.1.9")
        );
    }

    #[test]
    fn the_stamp_goes_on_every_answer() {
        let headers = HeaderMap::new();
        let asked = Asked {
            method: &Method::POST,
            headers: &headers,
            secure: true,
        };
        let stamp = Stamp {
            iptv: "offline".into(),
            catalog_version: Some("a.1".into()),
            home_version: Some("a.1.2".into()),
            ..Stamp::default()
        };
        let got = answer(&asked, Some(&stamp), StatusCode::UNAUTHORIZED, error("x"));
        let h = got.headers();
        assert_eq!(h["x-iptv"], "offline");
        assert_eq!(h["x-catalog-version"], "a.1");
        assert_eq!(h["x-home-version"], "a.1.2");
        assert_eq!(
            h["strict-transport-security"],
            "max-age=15552000; includeSubDomains"
        );
        let bare = Stamp {
            iptv: "online".into(),
            ..Stamp::default()
        };
        let got = answer(&asked, Some(&bare), StatusCode::OK, "{}".into());
        assert!(!got.headers().contains_key("x-catalog-version"));
    }
}
