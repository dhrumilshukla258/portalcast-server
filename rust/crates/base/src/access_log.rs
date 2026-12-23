//! Access-log lines for requests answered here instead of by Node, in the line Node's
//! `response` handler writes (src/server.ts), so its log and Admin's live log still show every
//! request. Node reads them from the control socket (`GET /access-log`, a stream of lines) and
//! logs each. Until it does, the last lines wait here.

use crate::body::{Body, BoxError};
use bytes::Bytes;
use http_body_util::BodyExt;
use hyper::body::Frame;
use std::collections::VecDeque;
use std::pin::Pin;
use std::sync::Mutex;
use std::task::{Context, Poll};
use tokio::sync::mpsc;

/// Lines kept while Node is not reading (start-up, a reconnect).
const WAITING: usize = 1000;
/// Lines in flight to Node; past that a burst drops lines rather than hold memory.
const IN_FLIGHT: usize = 4096;

#[derive(Default)]
pub struct AccessLog {
    state: Mutex<State>,
}

#[derive(Default)]
struct State {
    reader: Option<mpsc::Sender<Bytes>>,
    waiting: VecDeque<Bytes>,
}

impl AccessLog {
    pub fn line(&self, line: String) {
        let bytes = Bytes::from(line + "\n");
        let mut state = self.state.lock().unwrap_or_else(|e| e.into_inner());
        if let Some(reader) = &state.reader {
            match reader.try_send(bytes) {
                Ok(()) | Err(mpsc::error::TrySendError::Full(_)) => return,
                Err(mpsc::error::TrySendError::Closed(bytes)) => {
                    state.reader = None;
                    state.waiting.push_back(bytes);
                }
            }
        } else {
            state.waiting.push_back(bytes);
        }
        while state.waiting.len() > WAITING {
            state.waiting.pop_front();
        }
    }

    /// Node's reader: the waiting lines, then each new one. A new reader replaces the old.
    pub fn follow(&self) -> Body {
        let (tx, rx) = mpsc::channel(IN_FLIGHT);
        let mut state = self.state.lock().unwrap_or_else(|e| e.into_inner());
        for bytes in state.waiting.drain(..) {
            let _ = tx.try_send(bytes);
        }
        state.reader = Some(tx);
        Lines(rx).boxed_unsync()
    }
}

struct Lines(mpsc::Receiver<Bytes>);

impl hyper::body::Body for Lines {
    type Data = Bytes;
    type Error = BoxError;

    fn poll_frame(
        mut self: Pin<&mut Self>,
        cx: &mut Context<'_>,
    ) -> Poll<Option<Result<Frame<Bytes>, BoxError>>> {
        self.0
            .poll_recv(cx)
            .map(|line| line.map(|bytes| Ok(Frame::data(bytes))))
    }
}

/// The query as Node logs it: re-encoded as a form (URLSearchParams), `password` masked.
pub fn logged_query(query: Option<&str>) -> String {
    let Some(query) = query.filter(|q| !q.is_empty()) else {
        return String::new();
    };
    // URLSearchParams.set("password", "***"): the first one masked, later ones removed.
    let mut out = url::form_urlencoded::Serializer::new(String::new());
    let mut masked = false;
    for (key, value) in url::form_urlencoded::parse(query.as_bytes()) {
        if key == "password" {
            if !masked {
                out.append_pair("password", "***");
                masked = true;
            }
        } else {
            out.append_pair(&key, &value);
        }
    }
    let serialized = out.finish();
    if serialized.is_empty() {
        serialized
    } else {
        format!("?{serialized}")
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn queries_read_as_node_logs_them() {
        assert_eq!(logged_query(None), "");
        assert_eq!(logged_query(Some("")), "");
        assert_eq!(logged_query(Some("&")), "");
        assert_eq!(logged_query(Some("a")), "?a=");
        assert_eq!(
            logged_query(Some("q=a%20b+c&x=%E2%82%AC")),
            "?q=a+b+c&x=%E2%82%AC"
        );
        assert_eq!(
            logged_query(Some("username=u&password=secret&action=x&password=again")),
            "?username=u&password=***&action=x"
        );
    }

    #[tokio::test]
    async fn lines_wait_for_node_then_stream() {
        let log = AccessLog::default();
        log.line("one".into());
        let mut body = log.follow();
        log.line("two".into());
        let a = body.frame().await.unwrap().unwrap().into_data().unwrap();
        let b = body.frame().await.unwrap().unwrap().into_data().unwrap();
        assert_eq!((&a[..], &b[..]), (&b"one\n"[..], &b"two\n"[..]));
    }
}
