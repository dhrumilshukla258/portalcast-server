//! A form with one file in it (`multipart/form-data`), as the web app sends a picture.
//!
//! - **It fills nothing.** The whole form may be `most` bytes: one that says it is longer is refused unread, and
//!   one that turns out longer is dropped where it passes that. It must keep coming and come to its end in time.
//! - **The file's name and type are not looked at**, only whether it has a name, which makes it a file. What it is,
//!   its bytes say (sniff_image.rs).
//! - A second file, a field twice, a part without a name or a form that ends early is refused: nothing of it counts.
#![allow(dead_code)] // wired by the lead

use crate::admin::Refused;
use crate::body::Body;
use http_body_util::BodyExt;
use hyper::body::Body as _;
use std::ops::Range;
use std::time::Duration;
use tokio::time::timeout;

/// Nothing came for this long.
const SILENCE: Duration = Duration::from_secs(30);
/// 15 MB over a slow line.
const WHOLE: Duration = Duration::from_secs(5 * 60);
const PARTS_MAX: usize = 16;
/// The lines before a part's content.
const HEAD_MAX: usize = 4096;
const FIELD_MAX: usize = 4096;

/// What a form holds.
#[derive(Debug)]
pub struct Form {
    bytes: Vec<u8>,
    fields: Vec<(String, String)>,
    file: Option<(String, Range<usize>)>,
}

impl Form {
    pub fn field(&self, name: &str) -> Option<&str> {
        let field = self.fields.iter().find(|(its, _)| its == name);
        field.map(|(_, value)| value.as_str())
    }

    /// The file sent under this name, without a second copy of it.
    pub fn into_file(mut self, name: &str) -> Option<Vec<u8>> {
        let (_, place) = self.file.filter(|(its, _)| its == name)?;
        self.bytes.truncate(place.end);
        self.bytes.drain(..place.start);
        Some(self.bytes)
    }
}

fn unreadable() -> Refused {
    Refused::bad("The form cannot be read")
}

fn too_large(most: usize) -> Refused {
    let megabytes = most / (1024 * 1024);
    Refused::new(413, format!("The file is larger than {megabytes} MB"))
}

/// The boundary in a `Content-Type`; None: it is no form with files, or has none that can be used.
pub fn boundary_of(content_type: &str) -> Option<String> {
    let kind = content_type.split(';').next()?.trim();
    if !kind.eq_ignore_ascii_case("multipart/form-data") {
        return None;
    }
    let boundary = param(content_type, "boundary")?;
    let is_usable = (1..=70).contains(&boundary.len())
        && !boundary.ends_with(' ')
        && boundary.bytes().all(|b| (b' '..=b'~').contains(&b));
    is_usable.then_some(boundary)
}

/// Reads a form to its end.
pub async fn read_form(body: Body, boundary: &str, most: usize) -> Result<Form, Refused> {
    let bytes = timeout(WHOLE, read(body, most)).await;
    let bytes = bytes.unwrap_or_else(|_| Err(Refused::new(408, "The upload took too long")))?;
    let boundary = boundary.to_string();
    // 15 MB are looked through: not on a thread others are answered on.
    let form = tokio::task::spawn_blocking(move || parse(bytes, &boundary));
    form.await
        .unwrap_or_else(|_| Err(Refused::broken("a form was not read to its end")))
}

async fn read(mut body: Body, most: usize) -> Result<Vec<u8>, Refused> {
    let said = body.size_hint().exact();
    let said = said.map_or(Some(0), |length| usize::try_from(length).ok());
    let Some(said) = said.filter(|length| *length <= most) else {
        return Err(too_large(most));
    };
    let mut bytes = Vec::with_capacity(said);
    loop {
        let frame = timeout(SILENCE, body.frame()).await;
        let frame = frame.map_err(|_| Refused::new(408, "The upload stopped"))?;
        let Some(frame) = frame else {
            return Ok(bytes);
        };
        let frame = frame.map_err(|_| Refused::bad("The upload broke off"))?;
        let Ok(part) = frame.into_data() else {
            continue;
        };
        if part.len() > most - bytes.len() {
            return Err(too_large(most));
        }
        bytes.extend_from_slice(&part);
    }
}

/// Where `wanted` begins, from `from` on. `wanted` is not empty.
fn find(bytes: &[u8], wanted: &[u8], from: usize) -> Option<usize> {
    let last = bytes.len().checked_sub(wanted.len())?;
    let mut at = from;
    while at <= last {
        at += bytes[at..=last].iter().position(|b| *b == wanted[0])?;
        if bytes[at..].starts_with(wanted) {
            return Some(at);
        }
        at += 1;
    }
    None
}

fn parse(bytes: Vec<u8>, boundary: &str) -> Result<Form, Refused> {
    let line = format!("--{boundary}");
    let between = format!("\r\n{line}");
    let mut fields: Vec<(String, String)> = Vec::new();
    let mut file: Option<(String, Range<usize>)> = None;
    // Whatever stands before the first line counts for nothing.
    let mut at = if bytes.starts_with(line.as_bytes()) {
        line.len()
    } else {
        find(&bytes, between.as_bytes(), 0).ok_or_else(unreadable)? + between.len()
    };
    for _ in 0..PARTS_MAX {
        if bytes[at..].starts_with(b"--") {
            return Ok(Form {
                bytes,
                fields,
                file,
            });
        }
        while matches!(bytes.get(at), Some(b' ' | b'\t')) {
            at += 1;
        }
        if !bytes[at..].starts_with(b"\r\n") {
            return Err(unreadable());
        }
        // With the line end before them, so that a part without any is seen too.
        let near = &bytes[..bytes.len().min(at + HEAD_MAX)];
        let end = find(near, b"\r\n\r\n", at).ok_or_else(unreadable)?;
        let head = String::from_utf8_lossy(&bytes[at..end]).into_owned();
        let begin = end + 4;
        // The line end that closes the lines before may be the one before the next boundary.
        let close = find(&bytes, between.as_bytes(), begin - 2)
            .ok_or_else(|| Refused::bad("The upload broke off"))?;
        let content = begin..close.max(begin);
        let (name, is_file) = named(&head).ok_or_else(unreadable)?;
        if is_file {
            if file.is_some() {
                return Err(Refused::bad("Send one file at a time"));
            }
            file = Some((name, content));
        } else {
            if content.len() > FIELD_MAX || fields.iter().any(|(its, _)| *its == name) {
                return Err(unreadable());
            }
            let value = String::from_utf8_lossy(&bytes[content]).into_owned();
            fields.push((name, value));
        }
        at = close + between.len();
    }
    Err(unreadable())
}

/// A part's name, and whether it is a file.
fn named(head: &str) -> Option<(String, bool)> {
    let value = head.split("\r\n").find_map(|line| {
        let (name, value) = line.split_once(':')?;
        let is_it = name.trim().eq_ignore_ascii_case("content-disposition");
        is_it.then_some(value)
    })?;
    let kind = value.split(';').next()?.trim();
    if !kind.eq_ignore_ascii_case("form-data") {
        return None;
    }
    let is_file = param(value, "filename").is_some() || param(value, "filename*").is_some();
    Some((param(value, "name")?, is_file))
}

/// `; name=value` or `; name="value"` in a header's value, which begins with a word of its own.
fn param(value: &str, wanted: &str) -> Option<String> {
    let mut rest = value.split_once(';')?.1;
    loop {
        let (name, after) = rest.split_once('=')?;
        let after = after.trim_start();
        let (text, next) = match after.strip_prefix('"') {
            Some(quoted) => unquoted(quoted)?,
            None => {
                let (text, next) = after.split_once(';').unwrap_or((after, ""));
                (text.trim_end().to_string(), next)
            }
        };
        if name.trim().eq_ignore_ascii_case(wanted) {
            return Some(text);
        }
        rest = next.trim_start().trim_start_matches(';');
    }
}

/// A quoted text without its quotes, and what follows it. None: it does not end.
fn unquoted(text: &str) -> Option<(String, &str)> {
    let mut out = String::new();
    let mut signs = text.char_indices();
    while let Some((at, sign)) = signs.next() {
        match sign {
            '"' => return Some((out, &text[at + 1..])),
            // A browser writes a quote as %22; others as \". A backslash before anything else is one.
            '\\' if text[at + 1..].starts_with('"') => {
                out.push('"');
                signs.next();
            }
            sign => out.push(sign),
        }
    }
    None
}

#[cfg(test)]
pub(crate) mod tests {
    use super::*;
    use crate::body::BoxError;
    use bytes::Bytes;
    use http_body_util::Full;
    use hyper::body::Frame;
    use std::collections::VecDeque;
    use std::pin::Pin;
    use std::task::{Context, Poll};

    const B: &str = "----made0up";

    pub(crate) fn whole(bytes: &[u8]) -> Body {
        Full::new(Bytes::copy_from_slice(bytes))
            .map_err(|never| match never {})
            .boxed_unsync()
    }

    /// Parts as they come, without a length before them; the last may be an error.
    struct Pieces(VecDeque<Result<Vec<u8>, &'static str>>);

    impl hyper::body::Body for Pieces {
        type Data = Bytes;
        type Error = BoxError;

        fn poll_frame(
            mut self: Pin<&mut Self>,
            _: &mut Context<'_>,
        ) -> Poll<Option<Result<Frame<Bytes>, BoxError>>> {
            let next = self.0.pop_front();
            Poll::Ready(next.map(|part| match part {
                Ok(bytes) => Ok(Frame::data(bytes.into())),
                Err(why) => Err(why.into()),
            }))
        }
    }

    fn part(head: &str, content: &str) -> String {
        format!("--{B}\r\n{head}\r\n\r\n{content}\r\n")
    }

    fn kind() -> String {
        part("Content-Disposition: form-data; name=\"kind\"", "poster")
    }

    fn file(content: &str) -> String {
        part(
            "Content-Disposition: form-data; name=\"file\"; filename=\"../..\\\"; name=\\\"kind.png\"\r\nContent-Type: image/png",
            content,
        )
    }

    fn end() -> String {
        format!("--{B}--\r\n")
    }

    async fn form(text: String) -> Result<Form, Refused> {
        read_form(whole(text.as_bytes()), B, 1024 * 1024).await
    }

    #[tokio::test]
    async fn parts_come_in_any_order() {
        let content = "a\r\n--b\r\n\r\n----made0u\0";
        for text in [
            kind() + &file(content) + &end(),
            file(content) + &kind() + &end(),
            format!("before\r\n{}{}{}after", file(content), kind(), end()),
        ] {
            let form = form(text).await.unwrap();
            assert_eq!(form.field("kind"), Some("poster"));
            assert_eq!(form.field("file"), None);
            assert_eq!(form.into_file("file").unwrap(), content.as_bytes());
        }
        let empty = form(file("") + &end()).await.unwrap();
        assert_eq!(empty.into_file("file"), Some(Vec::new()));
        for text in [kind() + &end(), file("x") + &end()] {
            assert_eq!(form(text).await.unwrap().into_file("kind"), None);
        }
    }

    #[tokio::test]
    async fn what_is_not_a_whole_form_with_one_file_is_refused() {
        let nameless = part("Content-Disposition: form-data", "x");
        let bare = format!("--{B}\r\n\r\nx\r\n");
        let long = part(&format!("X: {}", "x".repeat(HEAD_MAX)), "x");
        for text in [
            String::new(),
            "nothing".into(),
            kind(),
            kind() + &file("x"),
            file("x").replace("\r\nx\r\n", "\r\nx"),
            file("x") + &file("y") + &end(),
            kind() + &kind() + &end(),
            nameless + &end(),
            bare + &end(),
            long + &end(),
            format!("--{B}x\r\n"),
            format!("--{B}"),
            (0..20)
                .map(|n| {
                    part(
                        &format!("Content-Disposition: form-data; name=\"f{n}\""),
                        "",
                    )
                })
                .collect::<String>()
                + &end(),
        ] {
            let refused = form(text.clone()).await.unwrap_err();
            assert_eq!(refused.status, 400, "{text:.60}");
        }
    }

    #[tokio::test]
    async fn a_form_is_not_longer_than_it_may_be() {
        let text = kind() + &file(&"x".repeat(500)) + &end();
        let bytes = text.as_bytes();
        assert!(read_form(whole(bytes), B, bytes.len()).await.is_ok());
        let refused = read_form(whole(bytes), B, bytes.len() - 1).await;
        assert_eq!(refused.unwrap_err().status, 413);
        // One that does not say how long it is.
        for (most, status) in [(bytes.len(), None), (bytes.len() - 1, Some(413))] {
            let pieces = bytes.chunks(7).map(|p| Ok(p.to_vec())).collect();
            let read = read_form(Pieces(pieces).boxed_unsync(), B, most).await;
            assert_eq!(read.err().map(|e| e.status), status);
        }
        let broken = Pieces([Ok(bytes.to_vec()), Err("gone")].into());
        let refused = read_form(broken.boxed_unsync(), B, 1024 * 1024).await;
        assert_eq!(refused.unwrap_err().message, "The upload broke off");
    }

    #[test]
    fn a_boundary_is_read_from_its_header() {
        let of = |text: &str| boundary_of(text);
        assert_eq!(of("multipart/form-data; boundary=abc"), Some("abc".into()));
        assert_eq!(
            of("Multipart/Form-Data; charset=utf-8; Boundary=\"a b;c\""),
            Some("a b;c".into())
        );
        let long = format!("multipart/form-data; boundary={}", "x".repeat(71));
        for text in [
            "",
            "application/json",
            "multipart/form-data",
            "multipart/form-data; boundary=",
            "multipart/form-data; boundary=\"abc",
            "multipart/mixed; boundary=abc",
            "multipart/form-data; boundary=\u{e9}",
            &long,
        ] {
            assert_eq!(of(text), None, "{text}");
        }
    }
}
