//! What Home's online lists ask of TMDB, as content/tmdb.ts asks it (`tmdbGet`, `fetchTrendingIds`,
//! `idsOf`, `fetchNowPlayingIds`, `fetchOnTheAirIds`, `fetchRegionProviders`,
//! `fetchPopularOnProviderIds`), and the plain GET the three online sources share (this one,
//! online_lists.rs for Netflix, sports_fetch.rs for sporting-events.org): redirects followed as
//! axios follows them, a size limit on what is read, and gzip opened.
//!
//! The TMDB key is held in a `Key`, which is never written out: not in a log, an error, or
//! `{:?}`. It travels as the `Authorization` header only, and is dropped when a redirect leaves the
//! site.
//!
//! Where Node's answer would differ from what this can hold (an id that is not a whole number
//! below 2^32, a provider that is not an object, a priority that is not a number) the call gives
//! `Err(Odd)`: the list is not fetched, as a failed fetch, and the old one stays.

use crate::upstream::{Ask, Facts, Got, Limits, Reach, Upstream};
use bytes::Bytes;
use http_body_util::{BodyExt, Limited};
use hyper::header::{self, HeaderMap, HeaderName, HeaderValue};
use hyper::{Method, StatusCode};
use portalcast_base::refused_keys;
use serde_json::Value;
use std::io::Read;
use std::sync::{Arc, LazyLock};
use std::time::Duration;
use url::{Host, Origin, Url};

/// tmdb.ts gives Node's side the same two, by the same rule (tmdbAddress.ts).
const BASE: &str = "https://api.themoviedb.org/3";
/// For the rehearsals of both programs (rust/tests/both): a stand-in for TMDB on this machine.
const TEST_ADDRESS: &str = "PORTALCAST_TEST_TMDB";
const NOT_HERE: &str = "PORTALCAST_TEST_TMDB is for tests: it may only be http://127.0.0.1:<port> or http://[::1]:<port>";

/// Where TMDB is.
#[derive(Debug, PartialEq)]
struct Site {
    base: String,
    /// The one place on this machine that may be asked. None: TMDB itself.
    stand_in: Option<Origin>,
}

static SITE: LazyLock<Result<Site, &'static str>> = LazyLock::new(|| {
    let site = match std::env::var(TEST_ADDRESS) {
        Ok(given) => site_of(&given),
        Err(std::env::VarError::NotPresent) => site_of(""),
        Err(_) => Err(NOT_HERE),
    };
    if let Ok(Site {
        stand_in: Some(origin),
        ..
    }) = &site
    {
        let at = origin.ascii_serialization();
        crate::log(serde_json::json!({ "event": "tmdb_is_a_stand_in", "at": at }));
    }
    site
});

/// `given`: the variable, "" when it is not set. What is wrong with it is said without it.
fn site_of(given: &str) -> Result<Site, &'static str> {
    if given.is_empty() {
        return Ok(Site {
            base: BASE.into(),
            stand_in: None,
        });
    }
    let url = Url::parse(given).map_err(|_| NOT_HERE)?;
    let is_here = match url.host() {
        Some(Host::Ipv4(ip)) => ip == std::net::Ipv4Addr::LOCALHOST,
        Some(Host::Ipv6(ip)) => ip == std::net::Ipv6Addr::LOCALHOST,
        _ => false,
    };
    let is_plain = url.scheme() == "http"
        && url.username().is_empty()
        && url.password().is_none()
        && url.query().is_none()
        && url.fragment().is_none();
    if !(is_here && is_plain) {
        return Err(NOT_HERE);
    }
    Ok(Site {
        base: url.as_str().trim_end_matches('/').to_string(),
        stand_in: Some(url.origin()),
    })
}

/// Before anything starts. Err: `PORTALCAST_TEST_TMDB` leads elsewhere, and the server must not start.
pub fn address_is_right() -> Result<(), &'static str> {
    SITE.as_ref().map(|_| ()).map_err(|why| *why)
}

/// This machine is no place to ask, but for the stand-in.
fn reach_of(url: &Url, stand_in: Option<&Origin>) -> Reach {
    if stand_in.is_some_and(|origin| *origin == url.origin()) {
        Reach::Trusted
    } else {
        Reach::Public
    }
}

/// tmdb.ts tmdbGet: `timeout: 5000`.
const GET_LIMIT: Duration = Duration::from_secs(5);
/// A TMDB page is about 40 KB; the most one is let to be.
const PAGE_MAX: usize = 4 * 1024 * 1024;
/// axios's default `maxRedirects`.
pub const REDIRECTS: usize = 5;
/// Node's client, for the sites that look at it.
pub const AGENT: &str = crate::stream_playlist::AXIOS;

/// For the sites of the online lists: no connection is kept for later, a few at once to a host.
pub const LIMITS: Limits = Limits {
    per_host: 4,
    idle_per_host: 0,
    first_byte: Duration::from_secs(60),
    silent: Duration::from_secs(60),
    ..Limits::IMAGES
};

/// The TMDB read token. Its text leaves only as the header.
#[derive(Clone, PartialEq)]
pub struct Key(String);

impl Key {
    /// None for no key: nothing is then asked of TMDB.
    pub fn new(text: &str) -> Option<Key> {
        (!text.is_empty()).then(|| Key(text.to_string()))
    }
}

impl std::fmt::Debug for Key {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str("Key(..)")
    }
}

/// An answer this cannot hold as Node would: the fetch counts as failed.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Odd(pub &'static str);

// ── the shared GET ──────────────────────────────────────────────────────────────

/// encodeURIComponent.
pub fn component(text: &str) -> String {
    use std::fmt::Write;
    text.bytes().fold(String::new(), |mut out, b| {
        if b.is_ascii_alphanumeric() || b"-_.!~*'()".contains(&b) {
            out.push(char::from(b));
        } else {
            let _ = write!(out, "%{b:02X}");
        }
        out
    })
}

/// One GET, redirects followed (`redirects` of them), the answer's body still to be read. The
/// `authorization` header goes no further than the site it was given to. Err: why there is no
/// answer, with no address or key in it.
pub async fn open(
    upstream: &Arc<Upstream>,
    url: &str,
    headers: &[(&'static str, &str)],
    redirects: usize,
) -> Result<Got, String> {
    let mut url = Url::parse(url).map_err(|_| "its address".to_string())?;
    let mut map = HeaderMap::new();
    for (name, value) in headers {
        let value = HeaderValue::from_str(value).map_err(|_| "a header that cannot be sent")?;
        map.insert(HeaderName::from_static(name), value);
    }
    map.insert(header::ACCEPT_ENCODING, HeaderValue::from_static("gzip"));
    let stand_in = SITE.as_ref().ok().and_then(|site| site.stand_in.as_ref());
    for _ in 0..=redirects {
        let ask = Ask {
            method: Method::GET,
            url: &url,
            headers: map.clone(),
            body: None,
            reach: reach_of(&url, stand_in),
            first_byte: None,
        };
        let got = upstream
            .open(ask, &Facts::default())
            .await
            .map_err(|failed| failed.to_string())?;
        if !got.status.is_redirection() {
            return Ok(got);
        }
        let next = got.headers.get(header::LOCATION);
        let next = next.and_then(|n| n.to_str().ok());
        let Some(next) = next else {
            return Ok(got);
        };
        let next = url.join(next).map_err(|_| "a redirect to nowhere")?;
        if next.origin() != url.origin() {
            map.remove(header::AUTHORIZATION);
        }
        url = next;
    }
    Err("too many redirects".into())
}

/// The whole body, at most `most` bytes (packed or not), gzip opened. Err: why not.
pub async fn whole(got: Got, most: usize) -> Result<Vec<u8>, &'static str> {
    let coding = got.headers.get(header::CONTENT_ENCODING);
    let coding = coding.map(|c| c.as_bytes().to_ascii_lowercase());
    let bytes: Bytes = Limited::new(got.body, most)
        .collect()
        .await
        .map_err(|_| "it broke off, or is too large")?
        .to_bytes();
    match coding.as_deref() {
        None | Some(b"" | b"identity") => Ok(bytes.to_vec()),
        Some(b"gzip" | b"x-gzip") => {
            let mut text = Vec::new();
            let mut unpacked = flate2::read::MultiGzDecoder::new(&*bytes).take(most as u64 + 1);
            if unpacked.read_to_end(&mut text).is_err() || text.len() > most {
                return Err("packed in a way that cannot be read");
            }
            Ok(text)
        }
        Some(_) => Err("packed in another way"),
    }
}

/// `Number(value)` for what a TMDB answer holds; None for the forms this does not read (a
/// string that is not plain decimal, an array, an object). NaN stays NaN.
fn js_number(value: &Value) -> Option<f64> {
    match value {
        Value::Null => Some(0.0),
        Value::Bool(b) => Some(f64::from(u8::from(*b))),
        Value::Number(n) => n.as_f64(),
        Value::String(s) => {
            let text = crate::settings::js_trim(s);
            if text.is_empty() {
                return Some(0.0);
            }
            let plain = |b: u8| b.is_ascii_digit() || b".eE+-".contains(&b);
            if text.bytes().all(plain) {
                Some(text.parse::<f64>().unwrap_or(f64::NAN))
            } else if text
                .chars()
                .any(|c| c.is_ascii_alphabetic() && !matches!(c, 'e' | 'E'))
            {
                // "abc" is NaN; "0x10", "Infinity" are numbers this does not read.
                let lower = text.to_ascii_lowercase();
                let odd = ["0x", "0o", "0b", "infinity", "+infinity", "-infinity"];
                (!odd.iter().any(|o| lower.starts_with(o))).then_some(f64::NAN)
            } else {
                Some(f64::NAN)
            }
        }
        Value::Array(_) | Value::Object(_) => None,
    }
}

// ── TMDB ────────────────────────────────────────────────────────────────────────

/// What TMDB said to one question. Only the first two say something about a title: after `NoAnswer`
/// nothing may be stored for it.
#[allow(dead_code)] // wired by the lead
#[derive(Clone, Debug, PartialEq)]
pub enum Said {
    Json(Value),
    /// A 404: there is none.
    Missing,
    NoAnswer,
}

/// The name refused_keys.rs knows TMDB by.
pub const TMDB: &str = "tmdb";

/// Whether TMDB takes the key: only a 401 says no, and only an answer to the question says yes.
fn note_key(key: &Key, status: StatusCode) {
    let is_refused = status == StatusCode::UNAUTHORIZED;
    if is_refused || status.is_success() || status == StatusCode::NOT_FOUND {
        refused_keys::note(TMDB, &key.0, is_refused);
    }
}

pub struct Tmdb {
    upstream: Arc<Upstream>,
}

impl Tmdb {
    pub fn new(upstream: Arc<Upstream>) -> Tmdb {
        Tmdb { upstream }
    }

    /// tmdb.ts tmdbGet: the JSON of `path` (with its query), or None for no key, no answer in 5 s,
    /// a status that is no success, or a body that is not JSON.
    pub async fn get(&self, key: Option<&Key>, path: &str) -> Option<Value> {
        let key = key?;
        let site = match &*SITE {
            Ok(site) => site,
            Err(why) => return fail(path, why),
        };
        let url = format!("{}{path}", site.base);
        let bearer = format!("Bearer {}", key.0);
        let headers = [
            ("authorization", bearer.as_str()),
            ("accept", "application/json, text/plain, */*"),
            ("user-agent", AGENT),
        ];
        let read = async {
            let got = open(&self.upstream, &url, &headers, REDIRECTS).await?;
            let status = got.status;
            note_key(key, status);
            if !status.is_success() {
                return Err(format!("status {}", status.as_u16()));
            }
            let body = whole(got, PAGE_MAX).await.map_err(String::from)?;
            Ok::<_, String>(body)
        };
        let body = match tokio::time::timeout(GET_LIMIT, read).await {
            Ok(Ok(body)) => body,
            Ok(Err(why)) => return fail(path, &why),
            Err(_) => return fail(path, "no answer in time"),
        };
        match serde_json::from_str(&String::from_utf8_lossy(&body)) {
            Ok(json) => Some(json),
            Err(_) => fail(path, "not JSON"),
        }
    }

    /// tmdb.ts tmdbAsk: as `get`, but "there is none" (a 404) is told apart from no answer: no key, no
    /// connection, too slow, any other status, or a body that is not JSON.
    #[allow(dead_code)] // wired by the lead
    pub async fn ask(&self, key: Option<&Key>, path: &str) -> Said {
        let Some(key) = key else {
            return Said::NoAnswer;
        };
        let site = match &*SITE {
            Ok(site) => site,
            Err(why) => {
                fail(path, why);
                return Said::NoAnswer;
            }
        };
        let url = format!("{}{path}", site.base);
        let bearer = format!("Bearer {}", key.0);
        let headers = [
            ("authorization", bearer.as_str()),
            ("accept", "application/json, text/plain, */*"),
            ("user-agent", AGENT),
        ];
        let read = async {
            let got = open(&self.upstream, &url, &headers, REDIRECTS).await?;
            note_key(key, got.status);
            match got.status {
                StatusCode::NOT_FOUND => return Ok(Said::Missing),
                status if !status.is_success() => {
                    return Err(format!("status {}", status.as_u16()));
                }
                _ => {}
            }
            let body = whole(got, PAGE_MAX).await?;
            let json = serde_json::from_str(&String::from_utf8_lossy(&body));
            json.map(Said::Json).map_err(|_| "not JSON".to_string())
        };
        let why = match tokio::time::timeout(GET_LIMIT, read).await {
            Ok(Ok(said)) => return said,
            Ok(Err(why)) => why,
            Err(_) => "no answer in time".to_string(),
        };
        fail(path, &why);
        Said::NoAnswer
    }

    /// fetchTrendingIds: [pages] x 20 ids, most trending first. None without a key or when the
    /// first page did not come; a later page that fails ends the list there.
    pub async fn trending_ids(
        &self,
        key: Option<&Key>,
        kind: &str,
        pages: u32,
    ) -> Result<Option<Vec<u32>>, Odd> {
        let mut out = Vec::new();
        for page in 1..=pages {
            let path = format!("/trending/{kind}/week?language=en-US&page={page}");
            let data = self.get(key, &path).await;
            let Some(results) = data.as_ref().and_then(|d| d.get("results")?.as_array()) else {
                return Ok((!out.is_empty()).then_some(out));
            };
            ids_into(results, &mut out)?;
        }
        Ok(Some(out))
    }

    /// idsOf: the ids of up to [pages] pages of a list endpoint whose path has its query already.
    async fn ids_of(
        &self,
        key: Option<&Key>,
        path: &str,
        pages: u32,
    ) -> Result<Option<Vec<u32>>, Odd> {
        let mut out = Vec::new();
        for page in 1..=pages {
            let data = self.get(key, &format!("{path}&page={page}")).await;
            let Some(data) = data else {
                return Ok((!out.is_empty()).then_some(out));
            };
            let Some(results) = data.get("results").and_then(Value::as_array) else {
                return Ok((!out.is_empty()).then_some(out));
            };
            ids_into(results, &mut out)?;
            // `page >= Number(data.total_pages || 1)`
            let total = match data.get("total_pages") {
                None | Some(Value::Null | Value::Bool(false)) => 1.0,
                Some(Value::String(s)) if s.is_empty() => 1.0,
                Some(Value::Number(n)) if n.as_f64() == Some(0.0) => 1.0,
                Some(t) => js_number(t).ok_or(Odd("total_pages"))?,
            };
            if f64::from(page) >= total {
                break;
            }
        }
        Ok(Some(out))
    }

    /// Films in cinemas now in `region`.
    pub async fn now_playing_ids(
        &self,
        key: Option<&Key>,
        region: &str,
        pages: u32,
    ) -> Result<Option<Vec<u32>>, Odd> {
        let path = format!(
            "/movie/now_playing?language=en-US&region={}",
            component(region)
        );
        self.ids_of(key, &path, pages).await
    }

    /// Series with an episode airing in the next 7 days.
    pub async fn on_the_air_ids(
        &self,
        key: Option<&Key>,
        pages: u32,
    ) -> Result<Option<Vec<u32>>, Odd> {
        self.ids_of(key, "/tv/on_the_air?language=en-US", pages)
            .await
    }

    /// fetchRegionProviders: the streaming services TMDB lists for `region`, most prominent first.
    pub async fn region_providers(
        &self,
        key: Option<&Key>,
        region: &str,
    ) -> Result<Option<Vec<(u32, String)>>, Odd> {
        let path = format!(
            "/watch/providers/movie?language=en-US&watch_region={}",
            component(region)
        );
        let data = self.get(key, &path).await;
        let Some(list) = data.as_ref().and_then(|d| d.get("results")?.as_array()) else {
            return Ok(None);
        };
        let mut found: Vec<(f64, u32, String)> = Vec::new();
        for p in list {
            // A provider that is not an object makes Node's `p.provider_id` throw.
            let Value::Object(p) = p else {
                return Err(Odd("a provider that is not an object"));
            };
            let id = match p.get("provider_id") {
                None => f64::NAN,
                Some(v) => js_number(v).ok_or(Odd("provider_id"))?,
            };
            // `String(p.provider_name || "")`
            let name = match p.get("provider_name") {
                None | Some(Value::Null | Value::Bool(false)) => String::new(),
                Some(Value::String(s)) => s.clone(),
                Some(_) => return Err(Odd("provider_name")),
            };
            // `Number(p.display_priorities?.[region] ?? p.display_priority ?? 999)`
            let own = p
                .get("display_priorities")
                .and_then(|d| d.get(region))
                .filter(|v| !v.is_null());
            let order = match own.or_else(|| p.get("display_priority").filter(|v| !v.is_null())) {
                None => 999.0,
                Some(v) => js_number(v).ok_or(Odd("display_priority"))?,
            };
            if !id.is_finite() || name.is_empty() {
                continue;
            }
            if order.is_nan() {
                // JavaScript's sort of an order it cannot compare: not reproduced.
                return Err(Odd("display_priority"));
            }
            let whole = id.fract() == 0.0 && (0.0..=f64::from(u32::MAX)).contains(&id);
            if !whole {
                return Err(Odd("provider_id"));
            }
            found.push((order, id as u32, name));
        }
        // A stable sort, as the engine's.
        found.sort_by(|a, b| a.0.total_cmp(&b.0));
        Ok(Some(found.into_iter().map(|(_, id, n)| (id, n)).collect()))
    }

    /// The most popular titles on one streaming service in `region`.
    pub async fn popular_on_provider_ids(
        &self,
        key: Option<&Key>,
        kind: &str,
        region: &str,
        provider: u32,
        pages: u32,
    ) -> Result<Option<Vec<u32>>, Odd> {
        let path = format!(
            "/discover/{kind}?language=en-US&sort_by=popularity.desc&watch_region={}&with_watch_providers={provider}",
            component(region)
        );
        self.ids_of(key, &path, pages).await
    }
}

/// `for (const r of data.results) if (Number.isFinite(Number(r?.id))) out.push(Number(r.id))`.
fn ids_into(results: &[Value], out: &mut Vec<u32>) -> Result<(), Odd> {
    for r in results {
        let Some(id) = r.as_object().and_then(|o| o.get("id")) else {
            continue;
        };
        let n = js_number(id).ok_or(Odd("an id"))?;
        if !n.is_finite() {
            continue;
        }
        if n.fract() != 0.0 || !(0.0..=f64::from(u32::MAX)).contains(&n) {
            return Err(Odd("an id this does not hold"));
        }
        out.push(n as u32);
    }
    Ok(())
}

/// A failed request is told once, with its path (no key is in it) and why.
fn fail(path: &str, why: &str) -> Option<Value> {
    let what = path.split('?').next().unwrap_or("");
    crate::log(serde_json::json!({ "event": "tmdb_request_failed", "path": what, "error": why }));
    None
}

/// Tests: a client whose names are `sites` (all at one public address) and whose every connection
/// ends at the stand-in on `port`.
#[cfg(any(test, feature = "testing"))]
pub fn stand_in(port: u16, sites: &[&str]) -> Arc<Upstream> {
    stand_in_with(port, sites, LIMITS)
}

/// The same with other limits.
#[cfg(any(test, feature = "testing"))]
pub fn stand_in_with(port: u16, sites: &[&str], limits: Limits) -> Arc<Upstream> {
    use std::collections::HashMap;
    use std::net::IpAddr;
    let address: IpAddr = "203.0.113.30".parse().unwrap();
    let names: HashMap<String, Vec<IpAddr>> = sites
        .iter()
        .map(|site| (site.to_string(), vec![address]))
        .collect();
    let detour = crate::upstream::Detour {
        port,
        dead: vec![],
        connected: Arc::default(),
    };
    Upstream::detoured(names, limits, detour)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::testing::sites::Stub;
    use serde_json::json;

    const SITE: &str = "api.themoviedb.org";

    fn page(ids: &[u32], total: u32) -> Value {
        let results: Vec<Value> = ids.iter().map(|id| json!({ "id": id })).collect();
        json!({ "text": json!({ "results": results, "total_pages": total }).to_string() })
    }

    async fn tmdb() -> (Arc<Stub>, Tmdb) {
        let (stub, port) = Stub::start().await;
        (stub, Tmdb::new(stand_in(port, &[SITE])))
    }

    fn key() -> Option<Key> {
        Key::new("a-key-of-this-test")
    }

    #[test]
    fn a_key_is_never_written_out() {
        let k = key().unwrap();
        assert_eq!(format!("{k:?}"), "Key(..)");
        assert_eq!(format!("{:#?}", Some(&k)), "Some(\n    Key(..),\n)");
        assert!(Key::new("").is_none());
    }

    #[test]
    fn a_stand_in_is_on_this_machine_or_refused() {
        let real = site_of("").unwrap();
        assert_eq!((real.base.as_str(), &real.stand_in), (BASE, &None));
        for (given, base) in [
            ("http://127.0.0.1:4000/3", "http://127.0.0.1:4000/3"),
            ("http://[::1]:4000/3/", "http://[::1]:4000/3"),
        ] {
            let site = site_of(given).unwrap();
            assert_eq!(site.base, base);
            let reach = |url: &str| reach_of(&Url::parse(url).unwrap(), site.stand_in.as_ref());
            assert_eq!(reach(&format!("{base}/movie/1")), Reach::Trusted);
            // Neither what else is on this machine, nor what it sends us on to.
            assert_eq!(reach("http://127.0.0.1:4001/3"), Reach::Public);
            assert_eq!(reach(BASE), Reach::Public);
        }
        let here = Url::parse("http://127.0.0.1:4000/3").unwrap();
        assert_eq!(reach_of(&here, None), Reach::Public);
        // test/tmdb-address.test.ts has the same list.
        for given in [
            "http://localhost:4000/3",
            "http://192.168.1.5:4000/3",
            "http://0.0.0.0:4000/3",
            "http://127.0.0.2:4000/3",
            "http://127.0.0.1.example.org/3",
            "http://[::ffff:127.0.0.1]:4000/3",
            "http://user:word@127.0.0.1:4000/3",
            "http://127.0.0.1:4000/3?to=http://example.org",
            "https://127.0.0.1:4000/3",
            "https://api.themoviedb.org/3",
            "127.0.0.1:4000",
            " ",
        ] {
            assert_eq!(site_of(given), Err(NOT_HERE), "{given}");
        }
    }

    #[test]
    fn numbers_are_read_as_javascript_reads_them() {
        let n = |v: Value| js_number(&v);
        assert_eq!(n(json!(5)), Some(5.0));
        assert_eq!(n(json!(null)), Some(0.0));
        assert_eq!(n(json!(true)), Some(1.0));
        assert_eq!(n(json!("12")), Some(12.0));
        assert_eq!(n(json!(" 7 ")), Some(7.0));
        assert_eq!(n(json!("")), Some(0.0));
        assert!(n(json!("abc")).unwrap().is_nan());
        assert!(n(json!("1-2")).unwrap().is_nan());
        assert_eq!(n(json!("0x10")), None);
        assert_eq!(n(json!("Infinity")), None);
        assert_eq!(n(json!([5])), None);
        assert_eq!(component("a b&é"), "a%20b%26%C3%A9");
    }

    #[tokio::test]
    async fn pages_are_asked_in_order_and_a_late_failure_ends_the_list() {
        let (stub, tmdb) = tmdb().await;
        let path = |n: u32| format!("{SITE}/3/trending/movie/week?language=en-US&page={n}");
        stub.show(json!({
            path(1): page(&[1, 2], 9), path(2): page(&[3], 9),
            path(3): { "status": 429, "text": "slow down" },
        }));
        let got = tmdb.trending_ids(key().as_ref(), "movie", 5).await;
        assert_eq!(got, Ok(Some(vec![1, 2, 3])));
        for n in 1..=3 {
            assert_eq!(stub.times(&path(n)), 1, "{n}");
        }
        // The first page failing is no list at all.
        stub.show(json!({ path(1): { "status": 429, "text": "slow down" } }));
        assert_eq!(
            tmdb.trending_ids(key().as_ref(), "movie", 5).await,
            Ok(None)
        );
        // No key: nothing is asked.
        assert_eq!(tmdb.trending_ids(None, "movie", 5).await, Ok(None));
        assert_eq!(stub.times(&path(1)), 1);
    }

    #[tokio::test]
    async fn a_key_that_is_not_taken_is_noted_until_it_is() {
        const KEY: &str = "a-key-that-is-refused";
        let (stub, tmdb) = tmdb().await;
        let key = Key::new(KEY);
        let page = |status: u16| {
            let page = json!({ "status": status, "text": "{}" });
            json!({ format!("{SITE}/3/movie/1"): page })
        };
        for (status, is_refused) in [(503, false), (401, true), (429, true), (200, false)] {
            stub.show(page(status));
            tmdb.ask(key.as_ref(), "/movie/1").await;
            assert_eq!(refused_keys::is_refused(TMDB, KEY), is_refused, "{status}");
        }
        stub.show(page(401));
        assert_eq!(tmdb.get(key.as_ref(), "/movie/1").await, None);
        assert!(refused_keys::is_refused(TMDB, KEY));
    }

    #[tokio::test]
    async fn the_token_is_sent_as_a_header_and_only_there() {
        let (stub, tmdb) = tmdb().await;
        let path = format!("{SITE}/3/tv/on_the_air?language=en-US&page=1");
        stub.show(json!({ path.clone(): page(&[7], 1) }));
        assert_eq!(
            tmdb.on_the_air_ids(key().as_ref(), 3).await,
            Ok(Some(vec![7]))
        );
        // total_pages 1: one page only.
        assert_eq!(stub.times("&page=2"), 0);
        assert_eq!(stub.times(&path), 1);
    }

    #[tokio::test]
    async fn odd_answers_are_a_failed_list_or_none() {
        let (stub, tmdb) = tmdb().await;
        let path = format!("{SITE}/3/tv/on_the_air?language=en-US&page=1");
        for body in [
            json!({ "results": [{ "id": 1.5 }] }),
            json!({ "results": [{ "id": -3 }] }),
            json!({ "results": [{ "id": 5_000_000_000u64 }] }),
            json!({ "results": [{ "id": [1] }] }),
        ] {
            stub.show(json!({ path.clone(): { "text": body.to_string() } }));
            let got = tmdb.on_the_air_ids(key().as_ref(), 1).await;
            assert!(got.is_err(), "{body}");
        }
        // Skipped and zero, as Number() makes them.
        let body = json!({ "results": [{ "x": 1 }, { "id": null }, { "id": "8" }, null, 4, { "id": "z" }] });
        stub.show(json!({ path.clone(): { "text": body.to_string() } }));
        assert_eq!(
            tmdb.on_the_air_ids(key().as_ref(), 1).await,
            Ok(Some(vec![0, 8]))
        );
        // Not JSON, not an object with results.
        for text in ["<html>", "[]", "null", "{\"results\":5}", ""] {
            stub.show(json!({ path.clone(): { "text": text } }));
            assert_eq!(
                tmdb.on_the_air_ids(key().as_ref(), 1).await,
                Ok(None),
                "{text}"
            );
        }
    }

    #[tokio::test]
    async fn a_cut_off_and_a_huge_answer_give_nothing() {
        let (stub, tmdb) = tmdb().await;
        let path = format!("{SITE}/3/movie/now_playing?language=en-US&region=US&page=1");
        stub.show(json!({ path.clone(): { "frame": "none" } }));
        assert_eq!(
            tmdb.now_playing_ids(key().as_ref(), "US", 3).await,
            Ok(None)
        );
        stub.show(json!({ path.clone(): { "n": PAGE_MAX + 1 } }));
        assert_eq!(
            tmdb.now_playing_ids(key().as_ref(), "US", 3).await,
            Ok(None)
        );
    }

    #[tokio::test]
    async fn providers_come_in_their_priority_order() {
        let (stub, tmdb) = tmdb().await;
        let path = format!("{SITE}/3/watch/providers/movie?language=en-US&watch_region=IN");
        let list = json!({ "results": [
            { "provider_id": 8, "provider_name": "Eight", "display_priorities": { "IN": 3 }, "display_priority": 1 },
            { "provider_id": "9", "provider_name": "Nine", "display_priority": 2 },
            { "provider_id": 10, "provider_name": "", "display_priority": 0 },
            { "provider_id": 11, "provider_name": "Eleven" },
            { "provider_id": 12, "provider_name": "Twelve", "display_priorities": { "IN": 3 } },
            { "provider_name": "No id", "display_priority": 0 },
        ] });
        stub.show(json!({ path.clone(): { "text": list.to_string() } }));
        let got = tmdb.region_providers(key().as_ref(), "IN").await;
        let names = ["Nine", "Eight", "Twelve", "Eleven"];
        let want: Vec<(u32, String)> = [9, 8, 12, 11]
            .into_iter()
            .zip(names)
            .map(|(i, n)| (i, n.into()))
            .collect();
        assert_eq!(got, Ok(Some(want)));
        for bad in [
            json!({ "results": [5] }),
            json!({ "results": [{ "provider_id": 1, "provider_name": "A", "display_priority": "x" }] }),
        ] {
            stub.show(json!({ path.clone(): { "text": bad.to_string() } }));
            assert!(tmdb.region_providers(key().as_ref(), "IN").await.is_err());
        }
        stub.show(json!({ path.clone(): { "text": "{}" } }));
        assert_eq!(tmdb.region_providers(key().as_ref(), "IN").await, Ok(None));
    }
}
