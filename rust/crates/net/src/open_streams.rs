//! What is being sent to viewers now, by whose link: so that it can be ended with the viewer's links
//! (stream_tokens.rs `end_viewer`), whoever sends it, this program or Node behind it.
//!
//! - Ending lets go of the body at once, also when the app has stopped reading and nobody asks for more: the
//!   provider's connection closes with it. The app's answer breaks off, so that no app takes it for whole.
//! - A body that is over, or whose app has gone, takes its own line out.

use crate::body::{Body, BoxError};
use bytes::Bytes;
use http_body_util::BodyExt;
use hyper::body::{Body as _, Frame, SizeHint};
use std::collections::HashMap;
use std::pin::Pin;
use std::sync::{Arc, Mutex, MutexGuard, PoisonError, Weak};
use std::task::{Context, Poll, Waker};

fn locked<T>(mutex: &Mutex<T>) -> MutexGuard<'_, T> {
    mutex.lock().unwrap_or_else(PoisonError::into_inner)
}

struct Held {
    /// None: it was ended.
    body: Option<Body>,
    /// The app has not been told yet.
    is_cut: bool,
    waker: Option<Waker>,
}

fn cut(held: &Mutex<Held>) {
    let (body, waker) = {
        let mut held = locked(held);
        let body = held.body.take();
        held.is_cut |= body.is_some();
        (body, held.waker.take())
    };
    drop(body);
    if let Some(waker) = waker {
        waker.wake();
    }
}

struct Line {
    viewer: Arc<str>,
    /// When its link was made.
    made_at: u64,
    held: Weak<Mutex<Held>>,
}

#[derive(Default)]
struct Lines {
    next: u64,
    all: HashMap<u64, Line>,
}

#[derive(Default)]
pub struct OpenStreams(Arc<Mutex<Lines>>);

/// Ends one body.
pub struct Cutter(Arc<Mutex<Held>>);

impl Cutter {
    pub fn cut(&self) {
        cut(&self.0);
    }
}

impl OpenStreams {
    /// The body as it is to be sent, and what ends it.
    pub fn follow(&self, viewer: Arc<str>, made_at: u64, body: Body) -> (Body, Cutter) {
        let held = Arc::new(Mutex::new(Held {
            body: Some(body),
            is_cut: false,
            waker: None,
        }));
        let id = {
            let mut lines = locked(&self.0);
            lines.next += 1;
            let id = lines.next;
            let line = Line {
                viewer,
                made_at,
                held: Arc::downgrade(&held),
            };
            lines.all.insert(id, line);
            id
        };
        let followed = Followed {
            id,
            held: held.clone(),
            lines: self.0.clone(),
        };
        (followed.boxed_unsync(), Cutter(held))
    }

    /// Ends what is open on the links these viewers got until `at`. How many.
    pub fn end(&self, viewers: &[String], at: u64) -> usize {
        let theirs: Vec<_> = locked(&self.0)
            .all
            .values()
            .filter(|line| line.made_at <= at && viewers.iter().any(|v| **v == *line.viewer))
            .filter_map(|line| line.held.upgrade())
            .collect();
        for held in &theirs {
            cut(held);
        }
        theirs.len()
    }

    pub fn count(&self) -> usize {
        locked(&self.0).all.len()
    }
}

struct Followed {
    id: u64,
    held: Arc<Mutex<Held>>,
    lines: Arc<Mutex<Lines>>,
}

impl Drop for Followed {
    fn drop(&mut self) {
        locked(&self.lines).all.remove(&self.id);
    }
}

impl hyper::body::Body for Followed {
    type Data = Bytes;
    type Error = BoxError;

    fn poll_frame(
        self: Pin<&mut Self>,
        cx: &mut Context<'_>,
    ) -> Poll<Option<Result<Frame<Bytes>, BoxError>>> {
        let mut held = locked(&self.held);
        let Some(body) = &mut held.body else {
            let is_news = std::mem::take(&mut held.is_cut);
            return Poll::Ready(is_news.then(|| Err("the viewer's links were ended".into())));
        };
        let polled = Pin::new(body).poll_frame(cx);
        if polled.is_pending() {
            held.waker = Some(cx.waker().clone());
        }
        polled
    }

    fn is_end_stream(&self) -> bool {
        let held = locked(&self.held);
        held.body
            .as_ref()
            .map_or(!held.is_cut, hyper::body::Body::is_end_stream)
    }

    fn size_hint(&self) -> SizeHint {
        let held = locked(&self.held);
        held.body
            .as_ref()
            .map_or_else(SizeHint::default, hyper::body::Body::size_hint)
    }
}
