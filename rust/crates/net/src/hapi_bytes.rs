//! Answers of an /api route that are not JSON objects: bytes and streams, as hapi 21 sends them
//! (its lib/headers.js and lib/transmit.js; recorded in rust/tests/cases/stream-relay.json). What it
//! adds to what a handler sets, in its order:
//!
//! - a charset to text types; CORS, the security headers and the answer stamp; `no-cache` when
//!   nothing else is said;
//! - a 304 by itself, for any status, when the answer has an ETag the app names or a Last-Modified
//!   not newer than the app's;
//! - a Range cut out of any 200 with a known length, whoever made it: one range is a 206, several
//!   are the whole, one that cannot be is a 416 without the extensions' headers.
//!
//! Unlike hapi, a stream is never compressed. hapi counts application/octet-stream as compressible,
//! so it gzips video for every app that accepts gzip, and then drops the length and the ranges.
//! Here such an app gets what an app without gzip gets; `Vary` is the same.

use crate::api::{self, Stamp};
use crate::body::{self, Body, BoxError};
use crate::web_app::{EXPOSED, Encoding, MIN_COMPRESS, accept_encoding, compress};
use bytes::Bytes;
use http_body_util::{BodyExt, Full};
use hyper::body::{Body as _, Frame, SizeHint};
use hyper::header::{self, HeaderMap, HeaderName, HeaderValue};
use hyper::{Method, Response, StatusCode};
use regex::Regex;
use std::pin::Pin;
use std::sync::LazyLock;
use std::task::{Context, Poll};

/// @hapi/ammo's headerRx: its `\s` in what a header can hold.
static RANGES: LazyLock<Regex> = LazyLock::new(|| {
    Regex::new(r"(?i-u)^bytes=[\t ,]*((?:[0-9]+-[0-9]*|-[0-9]+)(?:[\t ]*,[\t ]*(?:[0-9]+-[0-9]*|-[0-9]+))*)$")
        .expect("range header")
});

/// mime-db's types marked compressible that @hapi/mimos would not take for it by their name.
const COMPRESSIBLE: [&str; 41] = [
    "application/dart",
    "application/ecmascript",
    "application/javascript",
    "application/json",
    "application/octet-stream",
    "application/postscript",
    "application/raml+yaml",
    "application/rtf",
    "application/tar",
    "application/toml",
    "application/vnd.dart",
    "application/vnd.ms-fontobject",
    "application/vnd.ms-opentype",
    "application/wasm",
    "application/x-httpd-php",
    "application/x-javascript",
    "application/x-ns-proxy-autoconfig",
    "application/x-sh",
    "application/x-tar",
    "application/x-virtualbox-hdd",
    "application/x-virtualbox-ova",
    "application/x-virtualbox-ovf",
    "application/x-virtualbox-vbox",
    "application/x-virtualbox-vdi",
    "application/x-virtualbox-vhd",
    "application/x-virtualbox-vmdk",
    "application/x-www-form-urlencoded",
    "application/xml",
    "application/xml-dtd",
    "font/otf",
    "font/ttf",
    "image/bmp",
    "image/vnd.adobe.photoshop",
    "image/vnd.microsoft.icon",
    "image/vnd.ms-dds",
    "image/x-icon",
    "image/x-ms-bmp",
    "message/rfc822",
    "model/gltf-binary",
    "x-shader/x-fragment",
    "x-shader/x-vertex",
];

fn is_compressible(content_type: &str) -> bool {
    let name = content_type.split(';').next().unwrap_or("");
    let name = name.trim().to_ascii_lowercase();
    name.starts_with("text/")
        || ["+json", "+text", "+xml"].iter().any(|e| name.ends_with(e))
        || COMPRESSIBLE.contains(&&*name)
}

/// hapi's `response.contentType`.
fn with_charset(content_type: &str) -> String {
    let kind = content_type.trim();
    let is_text = kind.starts_with("text/")
        || kind.contains("application/json")
        || kind.contains("javascript");
    let has_charset = kind.match_indices(';').any(|(at, _)| {
        kind[at + 1..]
            .trim_start_matches(' ')
            .starts_with("charset=")
    });
    if !is_text || has_charset {
        return kind.to_string();
    }
    let end = if kind.ends_with(';') { " " } else { "; " };
    format!("{kind}{end}charset=utf-8")
}

pub enum Payload {
    Bytes(Bytes),
    Stream(Body),
}

/// What a handler answers with.
pub struct Made {
    pub status: StatusCode,
    /// The handler set the status itself: an empty 200 stays one (else hapi makes it a 204).
    pub fixed: bool,
    /// Without what this file adds. CORS, security and stamp headers in it are ignored.
    pub headers: HeaderMap,
    pub payload: Payload,
}

/// The request headers an answer depends on are there once at most, and can be read here as hapi
/// reads them. Ask before anything is fetched for the answer.
pub fn is_readable(headers: &HeaderMap) -> bool {
    let once = [
        header::RANGE,
        header::IF_RANGE,
        header::IF_NONE_MATCH,
        header::IF_MODIFIED_SINCE,
        header::ORIGIN,
        header::ACCEPT_ENCODING,
    ]
    .iter()
    .all(|name| {
        let mut values = headers.get_all(name).iter();
        values.next().is_none_or(|v| v.to_str().is_ok()) && values.next().is_none()
    });
    once && text(headers, header::IF_MODIFIED_SINCE)
        .is_none_or(|date| date.is_empty() || httpdate::parse_http_date(date).is_ok())
}

/// The answer. Err: hapi's would be one this cannot make; the request is left to Node.
pub async fn send(
    asked: &api::Asked<'_>,
    stamp: Option<&Stamp>,
    made: Made,
) -> Result<Response<Body>, &'static str> {
    let Made {
        mut status,
        fixed,
        headers: given,
        mut payload,
    } = made;
    let request = asked.headers;
    let is_head = *asked.method == Method::HEAD;
    let mut headers = envelope(asked, stamp);
    let mut vary = given.get(header::VARY).map_or(Ok(String::new()), |v| {
        v.to_str().map(String::from).map_err(|_| "vary")
    })?;
    add_vary(&mut vary, "origin");
    for (name, value) in &given {
        if *name == header::CACHE_CONTROL || !headers.contains_key(name) {
            headers.insert(name, value.clone());
        }
    }
    let content_type = match given.get(header::CONTENT_TYPE) {
        Some(value) => with_charset(value.to_str().map_err(|_| "type")?),
        None => "application/octet-stream".into(),
    };
    put(&mut headers, header::CONTENT_TYPE, &content_type);

    if status != StatusCode::NOT_MODIFIED && is_unmodified(request, &given)? {
        status = StatusCode::NOT_MODIFIED;
    }
    let has_body = !matches!(status, StatusCode::NOT_MODIFIED | StatusCode::NO_CONTENT);
    let mut length = match (&payload, given.get(header::CONTENT_LENGTH)) {
        _ if !has_body => None,
        (_, Some(given)) => {
            let given = given.to_str().ok().and_then(|v| v.parse::<u64>().ok());
            Some(given.ok_or("length")?)
        }
        (Payload::Bytes(bytes), None) => Some(bytes.len() as u64),
        (Payload::Stream(_), None) => None,
    };
    let negotiates =
        length.is_none_or(|n| n >= MIN_COMPRESS as u64) && is_compressible(&content_type);
    if negotiates {
        add_vary(&mut vary, "accept-encoding");
    }
    put(&mut headers, header::VARY, &vary);
    if length == Some(0) && !fixed && status == StatusCode::OK {
        status = StatusCode::NO_CONTENT;
        length = None;
    }

    let packs = negotiates
        && has_body
        && !is_head
        && status != StatusCode::PARTIAL_CONTENT
        && !given.contains_key(header::CONTENT_ENCODING);
    // Taken out first: a stream cannot be looked at across the wait below.
    let to_pack = match &payload {
        Payload::Bytes(bytes) if packs => Some(bytes.clone()),
        _ => None,
    };
    let encoding = accept_encoding(text(request, header::ACCEPT_ENCODING));
    if let (Some(bytes), Some(encoding @ (Encoding::Gzip | Encoding::Deflate))) =
        (to_pack, encoding)
    {
        let packed = tokio::task::spawn_blocking(move || compress(&bytes, encoding));
        let packed = packed.await.map_err(|_| "compress")?;
        put(&mut headers, header::CONTENT_ENCODING, encoding.name());
        headers.insert(header::CONTENT_LENGTH, packed.len().into());
        return Ok(built(status, headers, full(packed)));
    }

    if let Some(all) = length.filter(|n| *n > 0)
        && *asked.method == Method::GET
        && status == StatusCode::OK
    {
        headers.insert(header::ACCEPT_RANGES, HeaderValue::from_static("bytes"));
        let tag = given.get(header::ETAG).map(HeaderValue::as_bytes);
        let range = text(request, header::RANGE)
            .filter(|r| !r.is_empty())
            .filter(|_| {
                text(request, header::IF_RANGE)
                    .is_none_or(|t| t.is_empty() || Some(t.as_bytes()) == tag)
            });
        match cut(range, all) {
            Cut::Whole => {}
            Cut::None => return Ok(unsatisfiable(request, all)),
            Cut::Odd => return Err("range"),
            Cut::Part(from, to) => {
                status = StatusCode::PARTIAL_CONTENT;
                let place = format!("bytes {from}-{to}/{all}");
                put(&mut headers, header::CONTENT_RANGE, &place);
                let count = to - from + 1;
                length = Some(count);
                payload = match payload {
                    Payload::Bytes(bytes) => {
                        let (from, to) = (from as usize, to as usize);
                        Payload::Bytes(bytes.slice(from..=to))
                    }
                    Payload::Stream(body) => Payload::Stream(
                        Clip {
                            body: Some(body),
                            skip: from,
                            left: count,
                        }
                        .boxed_unsync(),
                    ),
                };
            }
        }
    }
    match length {
        Some(length) => {
            headers.insert(header::CONTENT_LENGTH, length.into());
        }
        None => {
            headers.remove(header::CONTENT_LENGTH);
        }
    }
    let body = match payload {
        // Dropping a stream ends what it comes from.
        _ if is_head => Untold.boxed_unsync(),
        _ if matches!(status, StatusCode::NOT_MODIFIED | StatusCode::NO_CONTENT) => body::empty(),
        Payload::Bytes(bytes) => full(bytes),
        Payload::Stream(body) => body,
    };
    Ok(built(status, headers, body))
}

fn built(status: StatusCode, headers: HeaderMap, body: Body) -> Response<Body> {
    let mut response = Response::new(body);
    *response.status_mut() = status;
    *response.headers_mut() = headers;
    response
}

/// What every /api answer carries: CORS, the security headers and the stamp, with `no-cache`.
fn envelope(asked: &api::Asked<'_>, stamp: Option<&Stamp>) -> HeaderMap {
    let mut like = api::answer(asked, stamp, StatusCode::OK, String::new());
    let mut headers = std::mem::take(like.headers_mut());
    for name in [
        header::CONTENT_TYPE,
        header::CONTENT_LENGTH,
        header::ACCEPT_RANGES,
        header::VARY,
    ] {
        headers.remove(name);
    }
    headers
}

/// hapi's `response.vary`: each name once, compared as it is written.
fn add_vary(vary: &mut String, name: &str) {
    if vary == "*" || vary.split(',').any(|v| v == name) {
        return;
    }
    if !vary.is_empty() {
        vary.push(',');
    }
    vary.push_str(name);
}

/// hapi's `Response.unmodified`: the ETag decides when both sides have one.
fn is_unmodified(request: &HeaderMap, answer: &HeaderMap) -> Result<bool, &'static str> {
    let named = text(request, header::IF_NONE_MATCH).filter(|v| !v.is_empty());
    if let (Some(tag), Some(named)) = (answer.get(header::ETAG), named) {
        return Ok(named
            .split(',')
            .any(|t| t.trim().as_bytes() == tag.as_bytes()));
    }
    let since = text(request, header::IF_MODIFIED_SINCE).filter(|v| !v.is_empty());
    let (Some(modified), Some(since)) = (answer.get(header::LAST_MODIFIED), since) else {
        return Ok(false);
    };
    let date = |text: &str| httpdate::parse_http_date(text).map_err(|_| "date");
    Ok(date(since)? >= date(modified.to_str().map_err(|_| "date")?)?)
}

enum Cut {
    Whole,
    Part(u64, u64),
    /// 416.
    None,
    /// Left to Node.
    Odd,
}

/// @hapi/ammo's reading of a Range, for a body of `length` bytes (never 0).
fn cut(range: Option<&str>, length: u64) -> Cut {
    let Some(range) = range else {
        return Cut::Whole;
    };
    let Some(list) = RANGES.captures(range).and_then(|c| c.get(1)) else {
        return Cut::None;
    };
    let last = length - 1;
    let mut parts = Vec::new();
    for part in list.as_str().split(',') {
        let Some((from, to)) = part.trim().split_once('-') else {
            return Cut::Odd;
        };
        // Beyond this JavaScript's numbers lose digits.
        if from.len() > 15 || to.len() > 15 {
            return Cut::Odd;
        }
        let number = |text: &str| text.parse::<u64>().unwrap_or(0);
        let (from, to) = match (from.is_empty(), to.is_empty()) {
            (false, false) => (number(from), number(to).min(last)),
            (false, true) => (number(from), last),
            (true, _) if number(to) > length => return Cut::Odd,
            (true, _) => (length - number(to), last),
        };
        if from > to {
            return Cut::None;
        }
        parts.push((from, to));
    }
    // Ranges that touch are one; ammo takes the later one's end, whatever the earlier one's.
    parts.sort_by_key(|(from, _)| *from);
    while let Some((from, to)) = parts.pop() {
        match parts.last_mut() {
            Some(before) if from <= before.1 + 1 => before.1 = to,
            // More than one: hapi sends the whole.
            Some(_) => return Cut::Whole,
            None => return Cut::Part(from, to),
        }
    }
    Cut::Whole
}

/// hapi's own 416: made after the extensions ran, so without their headers.
fn unsatisfiable(request: &HeaderMap, length: u64) -> Response<Body> {
    const JSON: &str = r#"{"statusCode":416,"error":"Requested Range Not Satisfiable","message":"Requested Range Not Satisfiable"}"#;
    let mut headers = HeaderMap::new();
    put(&mut headers, header::VARY, "origin");
    if let Some(origin) = text(request, header::ORIGIN) {
        put(&mut headers, header::ACCESS_CONTROL_ALLOW_ORIGIN, origin);
    }
    put(&mut headers, header::ACCESS_CONTROL_EXPOSE_HEADERS, EXPOSED);
    let place = format!("bytes */{length}");
    put(&mut headers, header::CONTENT_RANGE, &place);
    let kind = "application/json; charset=utf-8";
    put(&mut headers, header::CONTENT_TYPE, kind);
    put(&mut headers, header::CACHE_CONTROL, "no-cache");
    headers.insert(header::CONTENT_LENGTH, JSON.len().into());
    let body = full(Bytes::from_static(JSON.as_bytes()));
    built(StatusCode::RANGE_NOT_SATISFIABLE, headers, body)
}

fn text(headers: &HeaderMap, name: HeaderName) -> Option<&str> {
    headers.get(name).and_then(|v| v.to_str().ok())
}

fn put(headers: &mut HeaderMap, name: HeaderName, value: &str) {
    if let Ok(value) = HeaderValue::from_str(value) {
        headers.insert(name, value);
    }
}

fn full(bytes: Bytes) -> Body {
    Full::new(bytes)
        .map_err(|never| match never {})
        .boxed_unsync()
}

/// The body of an answer to HEAD: nothing, of a length hyper does not guess (it would write 0).
struct Untold;

impl hyper::body::Body for Untold {
    type Data = Bytes;
    type Error = BoxError;

    fn poll_frame(
        self: Pin<&mut Self>,
        _: &mut Context<'_>,
    ) -> Poll<Option<Result<Frame<Bytes>, BoxError>>> {
        Poll::Ready(None)
    }
}

/// `left` bytes of a body, after `skip`. Once it has them it lets go of the rest at once.
struct Clip {
    body: Option<Body>,
    skip: u64,
    left: u64,
}

impl hyper::body::Body for Clip {
    type Data = Bytes;
    type Error = BoxError;

    fn poll_frame(
        self: Pin<&mut Self>,
        cx: &mut Context<'_>,
    ) -> Poll<Option<Result<Frame<Bytes>, BoxError>>> {
        let me = self.get_mut();
        loop {
            let Some(body) = &mut me.body else {
                return Poll::Ready(None);
            };
            let frame = match std::task::ready!(Pin::new(body).poll_frame(cx)) {
                Some(Ok(frame)) => frame,
                other => {
                    me.body = None;
                    return Poll::Ready(other);
                }
            };
            let Ok(mut data) = frame.into_data() else {
                continue;
            };
            let before = me.skip.min(data.len() as u64);
            me.skip -= before;
            let mut data = data.split_off(before as usize);
            if data.is_empty() {
                // Much to skip on a fast line: the others get a turn.
                if before > 0 && me.skip > 0 {
                    cx.waker().wake_by_ref();
                    return Poll::Pending;
                }
                continue;
            }
            data.truncate(usize::try_from(me.left).unwrap_or(usize::MAX));
            me.left -= data.len() as u64;
            if me.left == 0 {
                me.body = None;
            }
            return Poll::Ready(Some(Ok(Frame::data(data))));
        }
    }

    fn is_end_stream(&self) -> bool {
        self.body.is_none()
    }

    fn size_hint(&self) -> SizeHint {
        SizeHint::with_exact(self.left)
    }
}

/// How an answer ended.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum End {
    Whole,
    /// What it comes from failed on the way.
    Broken,
    /// The app left before the end.
    Left,
}

/// The answer, with `then` called once when it was sent, or was not.
pub fn told(
    response: Response<Body>,
    is_head: bool,
    then: impl FnOnce(End) + Send + 'static,
) -> Response<Body> {
    let (parts, body) = response.into_parts();
    let status = parts.status;
    let nothing = is_head || matches!(status, StatusCode::NOT_MODIFIED | StatusCode::NO_CONTENT);
    let length = parts.headers.get(header::CONTENT_LENGTH);
    let left = match length.and_then(|v| v.to_str().ok()?.parse().ok()) {
        _ if nothing => Some(0),
        length => length,
    };
    let mut body = Told {
        body,
        left,
        then: Some(Box::new(then)),
    };
    // hyper does not ask a body that has nothing.
    if left == Some(0) || body.body.is_end_stream() {
        body.end(End::Whole);
    }
    Response::from_parts(parts, body.boxed_unsync())
}

struct Told {
    body: Body,
    /// Bytes still to come, when the answer names its length: hyper asks for no more after them.
    left: Option<u64>,
    then: Option<Box<dyn FnOnce(End) + Send>>,
}

impl Told {
    fn end(&mut self, how: End) {
        if let Some(then) = self.then.take() {
            then(how);
        }
    }
}

impl Drop for Told {
    fn drop(&mut self) {
        self.end(End::Left);
    }
}

impl hyper::body::Body for Told {
    type Data = Bytes;
    type Error = BoxError;

    fn poll_frame(
        self: Pin<&mut Self>,
        cx: &mut Context<'_>,
    ) -> Poll<Option<Result<Frame<Bytes>, BoxError>>> {
        let me = self.get_mut();
        let frame = std::task::ready!(Pin::new(&mut me.body).poll_frame(cx));
        match &frame {
            Some(Ok(frame)) => {
                let size = frame.data_ref().map_or(0, |d| d.len() as u64);
                me.left = me.left.map(|left| left.saturating_sub(size));
                if me.left == Some(0) || me.body.is_end_stream() {
                    me.end(End::Whole);
                }
            }
            Some(Err(_)) => me.end(End::Broken),
            None => me.end(End::Whole),
        }
        Poll::Ready(frame)
    }

    fn is_end_stream(&self) -> bool {
        self.body.is_end_stream()
    }

    fn size_hint(&self) -> SizeHint {
        self.body.size_hint()
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::{Arc, Mutex};

    /// A body of these pieces, and then perhaps an error.
    struct Pieces(Vec<&'static [u8]>, bool);

    impl hyper::body::Body for Pieces {
        type Data = Bytes;
        type Error = BoxError;

        fn poll_frame(
            mut self: Pin<&mut Self>,
            _: &mut Context<'_>,
        ) -> Poll<Option<Result<Frame<Bytes>, BoxError>>> {
            Poll::Ready(if !self.0.is_empty() {
                Some(Ok(Frame::data(Bytes::from_static(self.0.remove(0)))))
            } else if std::mem::take(&mut self.1) {
                Some(Err("cut".into()))
            } else {
                None
            })
        }
    }

    #[tokio::test]
    async fn a_part_is_cut_across_pieces() {
        for from in 0..9usize {
            for to in from..9 {
                let pieces: Vec<&[u8]> = vec![&b"abc"[..], b"d", b"efghi"];
                let clip = Clip {
                    // The error after the last piece is never met: the rest is let go.
                    body: Some(Pieces(pieces, true).boxed_unsync()),
                    skip: from as u64,
                    left: (to - from + 1) as u64,
                };
                let got = clip.collect().await.unwrap().to_bytes();
                assert_eq!(&got[..], &b"abcdefghi"[from..=to]);
            }
        }
    }

    #[tokio::test]
    async fn the_end_is_told_once() {
        let ends: Arc<Mutex<Vec<End>>> = Arc::default();
        let answer = |body: Body, length: Option<u64>, is_head: bool| {
            let mut response = Response::new(body);
            if let Some(length) = length {
                let headers = response.headers_mut();
                headers.insert(header::CONTENT_LENGTH, length.into());
            }
            let ends = ends.clone();
            told(response, is_head, move |end| ends.lock().unwrap().push(end))
        };
        let pieces = |cut| Pieces(vec![&b"abc"[..], b"d"], cut).boxed_unsync();
        // hyper stops asking once it has the length.
        let mut body = answer(pieces(false), Some(4), false).into_body();
        body.frame().await.unwrap().unwrap();
        assert!(ends.lock().unwrap().is_empty());
        body.frame().await.unwrap().unwrap();
        drop(body);
        let _ = answer(pieces(false), None, false)
            .into_body()
            .collect()
            .await;
        let _ = answer(pieces(true), None, false)
            .into_body()
            .collect()
            .await;
        let mut body = answer(pieces(false), Some(4), false).into_body();
        body.frame().await.unwrap().unwrap();
        drop(body);
        drop(answer(Untold.boxed_unsync(), Some(4), true));
        let told = ends.lock().unwrap().clone();
        let wanted = [End::Whole, End::Whole, End::Broken, End::Left, End::Whole];
        assert_eq!(told, wanted);
    }

    #[test]
    fn types_are_named_as_hapi_names_them() {
        for (given, sent) in [
            ("text/vtt", "text/vtt; charset=utf-8"),
            ("text/plain;", "text/plain; charset=utf-8"),
            ("text/plain;charset=x", "text/plain;charset=x"),
            ("text/plain;  charset=x", "text/plain;  charset=x"),
            ("Text/Plain", "Text/Plain"),
            ("video/mp4", "video/mp4"),
            ("x/javascript", "x/javascript; charset=utf-8"),
        ] {
            assert_eq!(with_charset(given), sent);
        }
        assert!(is_compressible("Application/Octet-Stream; x=1"));
        assert!(is_compressible("image/svg+xml"));
        assert!(!is_compressible("video/mp2t"));
        assert!(!is_compressible("application/vnd.apple.mpegurl"));
    }
}
