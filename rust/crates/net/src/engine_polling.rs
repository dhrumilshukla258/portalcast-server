//! Engine.IO 4 and the packets of Socket.IO 5, as much of them as the apps use, over long polling only:
//! the sessions live_connection.rs speaks through. Nothing here waits, reads a clock or knows who anyone
//! is; the caller brings the time (milliseconds that never run backwards).
//!
//! | Request | |
//! |---|---|
//! | GET without `sid` | a new session: `0{"sid", "upgrades": [], ...}`; no upgrades, so the app stays with polling |
//! | GET with `sid` | the packets queued for it, or a wait for the next one |
//! | POST with `sid` | packets from the app, several of them parted by 0x1e |
//!
//! A session id is the only thing that says whose session a request is for: it is 120 random bits and is
//! never told to anyone else (what others see is the id of the socket, another number) nor logged.
//!
//! A session ends when the app says so or hangs up on a waiting GET, when no answer to a ping comes, when
//! it never joins, sends what is no packet or too many of them, or does not fetch what is queued for it.
//! Its next request is then answered with "Session ID unknown", and the app connects anew.
//!
//! What is kept for an app is bounded while it is being queued, not afterwards, and counts until hyper has
//! taken it for the connection: `Parcel` is the body of an answer and tells how much of it is left. A large
//! one the app stops reading is given up after half a minute, and its session with it.
//!
//! A page's waiting GET takes one of the six connections a browser opens to a host over HTTP/1.1 (a
//! WebSocket took none of them). Over HTTP/2, as behind most proxies, there is no such limit.

use crate::body::BoxError;
use bytes::{Bytes, BytesMut};
use hyper::body::{Frame, SizeHint};
use std::collections::{HashMap, VecDeque};
use std::net::{IpAddr, Ipv6Addr};
use std::ops::Range;
use std::pin::Pin;
use std::sync::{Arc, Mutex, MutexGuard, PoisonError};
use std::task::{Context, Poll};
use tokio::sync::oneshot;

/// The times and the size socket.io has by default, which the handshake tells the apps.
pub const PING_EVERY: u64 = 25_000;
pub const PONG_WITHIN: u64 = 20_000;
pub const MAX_PAYLOAD: usize = 1_000_000;
/// A session that has not joined by then is closed (socket.io's connectTimeout).
pub const JOIN_WITHIN: u64 = 45_000;

/// What a waiting GET is told when its session ends: "that was all" or "closed by the server".
pub const NOOP: &str = "6";
pub const CLOSE: &str = "1";
const PING: &str = "2";
const SEPARATOR: char = '\u{1e}';

/// The packets of a session are counted over this long.
const WINDOW: u64 = 10_000;
/// What hyper takes of an answer at a time. An answer no larger than this is gone at once.
const PIECE: usize = 16 * 1024;
/// Packets are put together in one answer up to this size; the rest waits for the next GET.
const MAX_ANSWER: usize = MAX_PAYLOAD;
/// An app that takes nothing of its answer for this long is given up.
const STALLED: u64 = 30_000;
/// A session this young is not put out for another one.
const MIN_STAY: u64 = 10_000;
/// Deeper JSON is refused.
const MAX_DEPTH: usize = 128;
const MAX_NAMESPACE: usize = 200;

#[derive(Clone, Copy)]
pub struct Limits {
    /// Sessions, in all and from one address (an IPv6 network of 64 bits counts as one). All viewers have
    /// one address behind a proxy the server was not told to trust, so this is no small number.
    pub in_all: usize,
    pub per_address: usize,
    /// What may be kept for an app that does not fetch it, with what is on its way.
    pub queued_packets: usize,
    pub queued_bytes: usize,
    /// Packets from one app within ten seconds.
    pub sent: u32,
}

impl Default for Limits {
    fn default() -> Self {
        Limits {
            in_all: 2000,
            per_address: 200,
            queued_packets: 1000,
            queued_bytes: 2 * MAX_PAYLOAD,
            sent: 200,
        }
    }
}

/// The id of a session or a socket, in the form socket.io gives them. No Debug: a session's is a secret.
#[derive(Clone, Copy, PartialEq, Eq, Hash)]
pub struct Id([u8; 20]);

impl Id {
    /// None: the system has no random numbers.
    pub fn random() -> Option<Id> {
        let mut bytes = [0u8; 15];
        getrandom::fill(&mut bytes).ok()?;
        Id::read(&crate::secret::b64url(&bytes))
    }

    pub fn read(text: &str) -> Option<Id> {
        text.as_bytes().try_into().ok().map(Id)
    }

    pub fn as_str(&self) -> &str {
        std::str::from_utf8(&self.0).unwrap_or("")
    }
}

/// Why a request is refused, in Engine.IO's numbers.
#[derive(Clone, Copy, Debug, PartialEq)]
pub enum Refusal {
    Transport,
    UnknownSession,
    HandshakeMethod,
    BadRequest,
    Protocol,
    Full,
    /// The address is banned (security.rs): no new session.
    Banned,
}

impl Refusal {
    pub fn status(self) -> u16 {
        match self {
            Refusal::Full => 503,
            Refusal::Banned => 429,
            _ => 400,
        }
    }

    pub fn json(self) -> &'static str {
        match self {
            Refusal::Transport => r#"{"code":0,"message":"Transport unknown"}"#,
            Refusal::UnknownSession => r#"{"code":1,"message":"Session ID unknown"}"#,
            Refusal::HandshakeMethod => r#"{"code":2,"message":"Bad handshake method"}"#,
            Refusal::BadRequest => r#"{"code":3,"message":"Bad request"}"#,
            Refusal::Protocol => r#"{"code":5,"message":"Unsupported protocol version"}"#,
            Refusal::Full => r#"{"code":4,"message":"Too many connections"}"#,
            Refusal::Banned => r#"{"code":4,"message":"Forbidden"}"#,
        }
    }
}

/// The first packet of a session.
pub fn hello(id: &Id) -> String {
    format!(
        r#"0{{"sid":"{}","upgrades":[],"pingInterval":{PING_EVERY},"pingTimeout":{PONG_WITHIN},"maxPayload":{MAX_PAYLOAD}}}"#,
        id.as_str()
    )
}

/// The address sessions are counted under.
pub fn counted(address: &str) -> IpAddr {
    match address.parse::<IpAddr>().map(|ip| ip.to_canonical()) {
        Ok(IpAddr::V6(ip)) => {
            let network = u128::from(ip) >> 64 << 64;
            IpAddr::V6(Ipv6Addr::from(network))
        }
        Ok(ip) => ip,
        Err(_) => IpAddr::V6(Ipv6Addr::UNSPECIFIED),
    }
}

// ── answers ─────────────────────────────────────────────────────────────────────

/// What is left of one answer.
#[derive(Default)]
struct Load {
    packets: VecDeque<Bytes>,
    /// Bytes, with what parts the packets.
    left: usize,
    is_given_up: bool,
}

impl Load {
    /// The next `PIECE` of the body, put together from the packets.
    fn next(&mut self) -> Option<Bytes> {
        let mut piece = BytesMut::new();
        while piece.len() < PIECE
            && let Some(first) = self.packets.front_mut()
        {
            let room = PIECE - piece.len();
            if first.len() > room {
                piece.extend_from_slice(&first.split_to(room));
            } else {
                piece.extend_from_slice(first);
                self.packets.pop_front();
                if !self.packets.is_empty() {
                    piece.extend_from_slice(&[SEPARATOR as u8]);
                }
            }
        }
        self.left -= piece.len();
        (!piece.is_empty()).then(|| piece.freeze())
    }
}

#[derive(Default)]
struct Flight(Mutex<Load>);

impl Flight {
    fn load(&self) -> MutexGuard<'_, Load> {
        self.0.lock().unwrap_or_else(PoisonError::into_inner)
    }

    fn left(&self) -> usize {
        self.load().left
    }

    /// Frees what is left; hyper breaks the connection off when it asks for more.
    fn give_up(&self) {
        *self.load() = Load {
            is_given_up: true,
            ..Load::default()
        };
    }
}

/// The body a GET is answered with. The packets are those of the queue, not copies: they are put
/// together piece by piece as the connection takes them.
pub struct Parcel(Arc<Flight>);

impl Parcel {
    fn new(packets: VecDeque<Bytes>) -> Parcel {
        let bytes: usize = packets.iter().map(|packet| packet.len() + 1).sum();
        let load = Load {
            packets,
            left: bytes.saturating_sub(1),
            is_given_up: false,
        };
        Parcel(Arc::new(Flight(Mutex::new(load))))
    }

    pub fn of(packet: &'static str) -> Parcel {
        Parcel::new(VecDeque::from([Bytes::from_static(packet.as_bytes())]))
    }

    #[cfg(any(test, feature = "testing"))]
    pub fn text(self) -> String {
        let mut text = Vec::new();
        while let Some(piece) = self.0.load().next() {
            text.extend_from_slice(&piece);
        }
        String::from_utf8(text).unwrap()
    }
}

impl hyper::body::Body for Parcel {
    type Data = Bytes;
    type Error = BoxError;

    fn poll_frame(
        self: Pin<&mut Self>,
        _: &mut Context<'_>,
    ) -> Poll<Option<Result<Frame<Bytes>, BoxError>>> {
        let mut load = self.0.load();
        if load.is_given_up {
            return Poll::Ready(Some(Err("the app stopped reading".into())));
        }
        Poll::Ready(load.next().map(|piece| Ok(Frame::data(piece))))
    }

    fn is_end_stream(&self) -> bool {
        let load = self.0.load();
        load.left == 0 && !load.is_given_up
    }

    fn size_hint(&self) -> SizeHint {
        SizeHint::with_exact(self.0.left() as u64)
    }
}

impl Drop for Parcel {
    fn drop(&mut self) {
        // The app has all of it, or hung up.
        *self.0.load() = Load::default();
    }
}

/// A large answer under way, and since when nothing more of it was taken.
struct Watched {
    flight: Arc<Flight>,
    left: usize,
    since: u64,
}

// ── sessions ────────────────────────────────────────────────────────────────────

struct Session<S> {
    address: IpAddr,
    queue: Vec<Bytes>,
    queued_bytes: usize,
    /// The last large answer.
    flight: Option<Arc<Flight>>,
    /// The GET that waits, and the number of the last one.
    get: Option<oneshot::Sender<Parcel>>,
    get_number: u32,
    is_posting: bool,
    /// Something was queued since `settle`.
    is_touched: bool,
    /// More was to be queued than may be: it ends at `settle`.
    is_over: bool,
    opened: u64,
    /// When the next ping goes out, or, while an answer to one is awaited, when that is over.
    due: u64,
    awaits_pong: bool,
    /// Another packet has given the app more time for that answer, once.
    is_extended: bool,
    join_by: Option<u64>,
    window_from: u64,
    sent: u32,
    seat: S,
}

impl<S> Session<S> {
    fn in_flight(&self) -> usize {
        self.flight.as_ref().map_or(0, |flight| flight.left())
    }

    /// A large answer is still under way, and what waits is large too.
    fn is_clogged(&self) -> bool {
        self.queued_bytes > PIECE && self.in_flight() > 0
    }

    /// Whether `bytes` more may be kept in 1/`share` of what is allowed.
    fn has_room(&self, bytes: usize, limits: &Limits, share: usize) -> bool {
        self.queue.len() < limits.queued_packets / share
            && self.queued_bytes + self.in_flight() + bytes <= limits.queued_bytes / share
    }

    /// What is queued, as one answer; an empty queue keeps no memory.
    fn take(&mut self, watched: &mut Vec<Watched>) -> Parcel {
        let mut bytes = 0;
        let mut fits = 0;
        for packet in &self.queue {
            // One packet alone may be larger.
            if fits > 0 && bytes + packet.len() > MAX_ANSWER {
                break;
            }
            bytes += packet.len() + 1;
            fits += 1;
        }
        self.queued_bytes -= bytes;
        let packets = if fits == self.queue.len() {
            std::mem::take(&mut self.queue).into()
        } else {
            self.queue.drain(..fits).collect()
        };
        let parcel = Parcel::new(packets);
        if bytes > PIECE {
            self.flight = Some(parcel.0.clone());
            watched.push(Watched {
                flight: parcel.0.clone(),
                left: usize::MAX,
                since: 0,
            });
        }
        parcel
    }

    /// Takes back what is queued of an event whose packets start like this.
    fn forget(&mut self, start: &str) {
        let bytes = &mut self.queued_bytes;
        self.queue.retain(|packet| {
            let is_kept = !packet.starts_with(start.as_bytes());
            if !is_kept {
                *bytes -= packet.len() + 1;
            }
            is_kept
        });
    }
}

/// What a GET is answered with.
pub enum Got {
    Unknown,
    /// One waits already, or a large answer is not read and there is more: the session is to be closed.
    Overlap,
    Now(Parcel),
    /// The answer comes; the number tells this GET from later ones (`is_last_get`).
    Later(oneshot::Receiver<Parcel>, u32),
}

#[derive(Debug, PartialEq)]
pub enum Posting {
    Unknown,
    Overlap,
    Begun,
}

/// All sessions, each with what the caller keeps for it.
pub struct Sessions<S> {
    all: HashMap<Id, Session<S>>,
    addresses: HashMap<IpAddr, usize>,
    touched: Vec<Id>,
    watched: Vec<Watched>,
    limits: Limits,
}

impl<S> Sessions<S> {
    pub fn new(limits: Limits) -> Self {
        Sessions {
            all: HashMap::new(),
            addresses: HashMap::new(),
            touched: Vec::new(),
            watched: Vec::new(),
            limits,
        }
    }

    pub fn is_empty(&self) -> bool {
        self.all.is_empty() && self.watched.is_empty()
    }

    /// Who has to go so that `address` can open one more: when all places are taken, or all of its own,
    /// the one that has been there longest of those `may_go` takes. None: nobody has to, or nobody can.
    pub fn in_the_way(&self, address: IpAddr, now: u64, may_go: impl Fn(&S) -> bool) -> Option<Id> {
        let from_there = self.addresses.get(&address).copied().unwrap_or(0);
        let is_theirs = from_there >= self.limits.per_address;
        if !is_theirs && self.all.len() < self.limits.in_all {
            return None;
        }
        let candidates = self.all.iter().filter(|(_, session)| {
            (!is_theirs || session.address == address)
                && now.saturating_sub(session.opened) >= MIN_STAY
                && may_go(&session.seat)
        });
        let oldest = candidates.min_by_key(|(_, session)| session.opened);
        oldest.map(|(id, _)| *id)
    }

    pub fn open(&mut self, address: IpAddr, seat: S, now: u64) -> Result<Id, Refusal> {
        let from_there = self.addresses.get(&address).copied().unwrap_or(0);
        if self.all.len() >= self.limits.in_all || from_there >= self.limits.per_address {
            return Err(Refusal::Full);
        }
        let id = Id::random().ok_or(Refusal::Full)?;
        let session = Session {
            address,
            queue: Vec::new(),
            queued_bytes: 0,
            flight: None,
            get: None,
            get_number: 0,
            is_posting: false,
            is_touched: false,
            is_over: false,
            opened: now,
            due: now + PING_EVERY,
            awaits_pong: false,
            is_extended: false,
            join_by: Some(now + JOIN_WITHIN),
            window_from: now,
            sent: 0,
            seat,
        };
        self.all.insert(id, session);
        *self.addresses.entry(address).or_default() += 1;
        Ok(id)
    }

    pub fn seat(&mut self, id: &Id) -> Option<&mut S> {
        self.all.get_mut(id).map(|session| &mut session.seat)
    }

    /// The address it is counted under.
    pub fn address(&self, id: &Id) -> Option<IpAddr> {
        self.all.get(id).map(|session| session.address)
    }

    pub fn seats(&self) -> impl Iterator<Item = &S> {
        self.all.values().map(|session| &session.seat)
    }

    /// The sessions whose seat `pick` takes.
    pub fn ids(&self, pick: impl Fn(&S) -> bool) -> Vec<Id> {
        let picked = self.all.iter().filter(|(_, session)| pick(&session.seat));
        picked.map(|(id, _)| *id).collect()
    }

    pub fn any(&self, pick: impl Fn(&S) -> bool) -> bool {
        self.seats().any(pick)
    }

    /// It has joined: it may stay.
    pub fn joined(&mut self, id: &Id) {
        if let Some(session) = self.all.get_mut(id) {
            session.join_by = None;
        }
    }

    /// It has left, and must join again to stay.
    pub fn left(&mut self, id: &Id, now: u64) {
        if let Some(session) = self.all.get_mut(id) {
            session.join_by = Some(now + JOIN_WITHIN);
        }
    }

    pub fn get(&mut self, id: &Id) -> Got {
        let Some(session) = self.all.get_mut(id) else {
            return Got::Unknown;
        };
        if session.get.is_some() || session.is_clogged() {
            return Got::Overlap;
        }
        session.get_number = session.get_number.wrapping_add(1);
        if !session.queue.is_empty() {
            return Got::Now(session.take(&mut self.watched));
        }
        let (answer, waiting) = oneshot::channel();
        session.get = Some(answer);
        Got::Later(waiting, session.get_number)
    }

    /// What is queued, for a test that looks without asking.
    #[cfg(any(test, feature = "testing"))]
    pub fn taken(&mut self, id: &Id) -> Option<String> {
        let session = self.all.get_mut(id)?;
        let is_empty = session.queue.is_empty();
        (!is_empty).then(|| session.take(&mut self.watched).text())
    }

    pub fn is_last_get(&self, id: &Id, number: u32) -> bool {
        self.all
            .get(id)
            .is_some_and(|session| session.get_number == number)
    }

    pub fn start_post(&mut self, id: &Id) -> Posting {
        match self.all.get_mut(id) {
            None => Posting::Unknown,
            Some(session) if session.is_posting => Posting::Overlap,
            Some(session) => {
                session.is_posting = true;
                Posting::Begun
            }
        }
    }

    pub fn end_post(&mut self, id: &Id) {
        if let Some(session) = self.all.get_mut(id) {
            session.is_posting = false;
        }
    }

    /// Counts a packet from the app. False: it sends too many, or there is no such session.
    pub fn heard(&mut self, id: &Id, is_pong: bool, now: u64) -> bool {
        let Some(session) = self.all.get_mut(id) else {
            return false;
        };
        if now.saturating_sub(session.window_from) >= WINDOW {
            session.window_from = now;
            session.sent = 0;
        }
        session.sent += 1;
        if is_pong {
            session.awaits_pong = false;
            session.due = now + PING_EVERY;
        } else if session.awaits_pong && !session.is_extended {
            session.is_extended = true;
            session.due = now + PONG_WITHIN;
        }
        session.sent <= self.limits.sent
    }

    /// Queues a packet for one session; it goes out at `settle`.
    pub fn push(&mut self, id: &Id, packet: Bytes) {
        if let Some(session) = self.all.get_mut(id) {
            queue(&mut self.touched, &self.limits, *id, session, packet);
        }
    }

    /// The same, but only while no more than half of what may be kept is: what one app sends another
    /// must not end the other's session. Otherwise it is dropped.
    pub fn push_if_room(&mut self, id: &Id, packet: Bytes) {
        if let Some(session) = self.all.get_mut(id)
            && session.has_room(packet.len() + 1, &self.limits, 2)
        {
            queue(&mut self.touched, &self.limits, *id, session, packet);
        }
    }

    /// The same, in place of those queued that start with `start`: only the newest counts.
    pub fn push_newest(&mut self, id: &Id, start: &str, packet: Bytes) {
        if let Some(session) = self.all.get_mut(id) {
            session.forget(start);
            queue(&mut self.touched, &self.limits, *id, session, packet);
        }
    }

    /// The same packet for every session whose seat `pick` takes; its text is held once.
    pub fn push_where(&mut self, packet: &Bytes, pick: impl Fn(&S) -> bool) {
        for (id, session) in &mut self.all {
            if pick(&session.seat) {
                let packet = packet.clone();
                queue(&mut self.touched, &self.limits, *id, session, packet);
            }
        }
    }

    /// Both: the newest, for everyone `pick` takes.
    pub fn push_newest_where(&mut self, start: &str, packet: &Bytes, pick: impl Fn(&S) -> bool) {
        for (id, session) in &mut self.all {
            if pick(&session.seat) {
                session.forget(start);
                let packet = packet.clone();
                queue(&mut self.touched, &self.limits, *id, session, packet);
            }
        }
    }

    /// Answers the GETs that have waited for what was queued. Gives back the sessions that do not fetch
    /// what is kept for them: the caller closes them, and calls this again if that queued more.
    pub fn settle(&mut self) -> Vec<Id> {
        let mut slow = Vec::new();
        for id in std::mem::take(&mut self.touched) {
            let Some(session) = self.all.get_mut(&id) else {
                continue;
            };
            session.is_touched = false;
            if session.is_over {
                slow.push(id);
            } else if !session.queue.is_empty()
                && let Some(get) = session.get.take()
            {
                if session.is_clogged() {
                    session.get = Some(get);
                    slow.push(id);
                } else {
                    // Should the app be gone, its GET ends the session itself.
                    let _ = get.send(session.take(&mut self.watched));
                }
            }
        }
        slow
    }

    /// Ends a session; a GET that waits is told `last`.
    pub fn close(&mut self, id: &Id, last: &'static str) -> Option<S> {
        let session = self.all.remove(id)?;
        if let Some(count) = self.addresses.get_mut(&session.address) {
            *count -= 1;
            if *count == 0 {
                self.addresses.remove(&session.address);
            }
        }
        if let Some(get) = session.get {
            let _ = get.send(Parcel::of(last));
        }
        Some(session.seat)
    }

    /// Queues the pings that are due, and gives back the sessions whose time is over.
    pub fn sweep(&mut self, now: u64) -> Vec<Id> {
        let mut given_up = Vec::new();
        self.watched.retain_mut(|watched| {
            let left = watched.flight.left();
            if left != watched.left {
                watched.left = left;
                watched.since = now;
            } else if now.saturating_sub(watched.since) >= STALLED {
                watched.flight.give_up();
                given_up.push(watched.flight.clone());
                return false;
            }
            left > 0
        });
        let mut over = Vec::new();
        for (id, session) in &mut self.all {
            let is_late = session.awaits_pong && now >= session.due
                || (session.flight.as_ref())
                    .is_some_and(|flight| given_up.iter().any(|given| Arc::ptr_eq(given, flight)));
            if is_late || session.join_by.is_some_and(|by| now >= by) {
                over.push(*id);
            } else if now >= session.due {
                session.awaits_pong = true;
                session.is_extended = false;
                session.due = now + PONG_WITHIN;
                let ping = Bytes::from_static(PING.as_bytes());
                queue(&mut self.touched, &self.limits, *id, session, ping);
            }
        }
        over
    }
}

/// Keeps `packet` for the app, or, when that is more than may be kept, nothing any more.
fn queue<S>(
    touched: &mut Vec<Id>,
    limits: &Limits,
    id: Id,
    session: &mut Session<S>,
    packet: Bytes,
) {
    if session.is_over {
        return;
    }
    let bytes = packet.len() + 1;
    // One packet alone may be as large as an app can send it.
    if session.has_room(bytes, limits, 1) || session.queue.is_empty() && session.in_flight() == 0 {
        session.queued_bytes += bytes;
        session.queue.push(packet);
    } else {
        session.is_over = true;
        session.queued_bytes = 0;
        session.queue = Vec::new();
    }
    if !session.is_touched {
        session.is_touched = true;
        touched.push(id);
    }
}

// ── packets ─────────────────────────────────────────────────────────────────────

/// A packet of Engine.IO, from the app.
#[derive(Debug, PartialEq)]
pub enum Packet<'a> {
    Message(&'a str),
    Pong,
    Close,
    /// Without a meaning here.
    Other,
    /// No packet, a ping (they are the server's), or a binary one (no app sends them).
    Broken,
}

pub fn packets(body: &str) -> impl Iterator<Item = Packet<'_>> {
    body.split(SEPARATOR)
        .map(|packet| match packet.as_bytes().first() {
            Some(b'4') => Packet::Message(&packet[1..]),
            Some(b'3') => Packet::Pong,
            Some(b'1') => Packet::Close,
            Some(b'0' | b'5' | b'6') => Packet::Other,
            _ => Packet::Broken,
        })
}

/// A packet of Socket.IO, from the app.
#[derive(Debug, PartialEq)]
pub enum Said<'a> {
    Join,
    /// Another namespace than `/`; there is none.
    JoinElsewhere(&'a str),
    Leave,
    /// An event's name and its arguments, each a JSON text.
    Event(String, Vec<&'a str>),
    /// An acknowledgement (none is ever asked for), or an event nobody can listen for.
    Nothing,
    /// The session is to be closed.
    Broken,
}

/// Names socket.io-parser refuses.
const RESERVED: [&str; 6] = [
    "connect",
    "connect_error",
    "disconnect",
    "disconnecting",
    "newListener",
    "removeListener",
];

impl<'a> Said<'a> {
    /// `<kind>[/<namespace>,][<id>][<JSON>]`
    pub fn read(text: &'a str) -> Said<'a> {
        let Some(kind @ b'0'..=b'3') = text.as_bytes().first().copied() else {
            return Said::Broken;
        };
        let rest = &text[1..];
        let (space, rest) = if rest.starts_with('/') {
            rest.split_once(',').unwrap_or((rest, ""))
        } else {
            ("/", rest)
        };
        let data = rest.trim_start_matches(|c: char| c.is_ascii_digit());
        if space.len() > MAX_NAMESPACE || !(data.is_empty() || is_json(data)) {
            return Said::Broken;
        }
        let opens = data.trim_start().as_bytes().first().copied();
        let fits = match kind {
            b'0' => matches!(opens, None | Some(b'{')),
            b'1' => opens.is_none(),
            _ => matches!(opens, None | Some(b'[')),
        };
        match (kind, space) {
            _ if !fits => Said::Broken,
            (b'0', "/") => Said::Join,
            (b'0', _) => Said::JoinElsewhere(space),
            (b'1', "/") => Said::Leave,
            (b'3', "/") => Said::Nothing,
            (_, "/") if data.is_empty() => Said::Nothing,
            (_, "/") => Said::event(data),
            _ => Said::Broken,
        }
    }

    fn event(data: &'a str) -> Said<'a> {
        let mut arguments = elements(data).unwrap_or_default();
        if arguments.is_empty() {
            return Said::Broken;
        }
        let name = arguments.remove(0);
        match name.as_bytes().first() {
            Some(b'"') => match string(name) {
                Some(name) if RESERVED.contains(&name.as_str()) => Said::Broken,
                Some(name) => Said::Event(name, arguments),
                None => Said::Nothing,
            },
            Some(b'-' | b'0'..=b'9') => Said::Nothing,
            _ => Said::Broken,
        }
    }
}

// ── JSON, left as it was written ────────────────────────────────────────────────
//
// What one app sends another is passed on as its text: checked, since it goes into a packet of ours, but
// not read and written again. The apps write it with JSON.stringify, so it is what Node would write too.

pub fn is_json(text: &str) -> bool {
    let bytes = text.as_bytes();
    value_end(bytes, blank(bytes, 0), 0, &mut |_, _| {})
        .is_some_and(|end| blank(bytes, end) == bytes.len())
}

/// The items of an array; None for anything else. `text` is JSON (`is_json`).
pub fn elements(text: &str) -> Option<Vec<&str>> {
    let mut found = Vec::new();
    inside(text, b'[', &mut |_, value| found.push(&text[value]))?;
    Some(found)
}

/// The members of an object, in their order. `text` is JSON (`is_json`).
pub fn members(text: &str) -> Option<Vec<(String, &str)>> {
    let mut found = Vec::new();
    inside(text, b'{', &mut |key, value| {
        found.push((string(&text[key]).unwrap_or_default(), &text[value]));
    })?;
    Some(found)
}

/// A member's value; the last one counts, as in JavaScript.
pub fn member<'a>(members: &[(String, &'a str)], name: &str) -> Option<&'a str> {
    let found = members.iter().rev().find(|(key, _)| key == name);
    found.map(|(_, value)| *value)
}

/// The text of a JSON string; None for other values, and for half a character pair.
pub fn string(json: &str) -> Option<String> {
    serde_json::from_str(json).ok()
}

/// Told of each item of a list: where its key is (empty in an array) and where its value.
type Each<'a> = &'a mut dyn FnMut(Range<usize>, Range<usize>);

fn inside(text: &str, open: u8, each: Each) -> Option<()> {
    let bytes = text.as_bytes();
    let at = blank(bytes, 0);
    if bytes.get(at) != Some(&open) {
        return None;
    }
    value_end(bytes, at, 0, each).map(|_| ())
}

fn blank(bytes: &[u8], from: usize) -> usize {
    let is_blank = |b: &&u8| matches!(b, b' ' | b'\t' | b'\n' | b'\r');
    from + bytes[from..].iter().take_while(is_blank).count()
}

/// Where the value that starts at `at` ends. `each` hears of its items, not of theirs.
fn value_end(bytes: &[u8], at: usize, depth: usize, each: Each) -> Option<usize> {
    let word = |word: &[u8]| bytes[at..].starts_with(word).then_some(at + word.len());
    match *bytes.get(at)? {
        b'"' => string_end(bytes, at),
        b'{' | b'[' if depth < MAX_DEPTH => list_end(bytes, at, depth, each),
        b't' => word(b"true"),
        b'f' => word(b"false"),
        b'n' => word(b"null"),
        b'-' | b'0'..=b'9' => number_end(bytes, at),
        _ => None,
    }
}

fn list_end(bytes: &[u8], at: usize, depth: usize, each: Each) -> Option<usize> {
    let is_object = bytes[at] == b'{';
    let close = if is_object { b'}' } else { b']' };
    let mut at = blank(bytes, at + 1);
    if *bytes.get(at)? == close {
        return Some(at + 1);
    }
    loop {
        let mut key = at..at;
        if is_object {
            key.end = string_end(bytes, at)?;
            at = blank(bytes, key.end);
            if *bytes.get(at)? != b':' {
                return None;
            }
            at = blank(bytes, at + 1);
        }
        let end = value_end(bytes, at, depth + 1, &mut |_, _| {})?;
        each(key, at..end);
        at = blank(bytes, end);
        match *bytes.get(at)? {
            b',' => at = blank(bytes, at + 1),
            c if c == close => return Some(at + 1),
            _ => return None,
        }
    }
}

fn string_end(bytes: &[u8], at: usize) -> Option<usize> {
    if *bytes.get(at)? != b'"' {
        return None;
    }
    let mut at = at + 1;
    loop {
        at += match *bytes.get(at)? {
            b'"' => return Some(at + 1),
            b'\\' => match *bytes.get(at + 1)? {
                b'"' | b'\\' | b'/' | b'b' | b'f' | b'n' | b'r' | b't' => 2,
                b'u' => {
                    let digits = bytes.get(at + 2..at + 6)?;
                    if !digits.iter().all(u8::is_ascii_hexdigit) {
                        return None;
                    }
                    6
                }
                _ => return None,
            },
            0..=0x1f => return None,
            _ => 1,
        };
    }
}

fn number_end(bytes: &[u8], at: usize) -> Option<usize> {
    // The end of the digits from `from` on; there must be one.
    let digits = |from: usize| {
        let count = bytes[from..].iter().take_while(|b| b.is_ascii_digit());
        let end = from + count.count();
        (end > from).then_some(end)
    };
    let first = at + usize::from(bytes[at] == b'-');
    let mut end = digits(first)?;
    if bytes[first] == b'0' && end > first + 1 {
        return None;
    }
    if bytes.get(end) == Some(&b'.') {
        end = digits(end + 1)?;
    }
    if let Some(b'e' | b'E') = bytes.get(end) {
        let has_sign = matches!(bytes.get(end + 1), Some(b'+' | b'-'));
        end = digits(end + 1 + usize::from(has_sign))?;
    }
    Some(end)
}

/// What the map of sessions holds for one, without what is queued.
#[cfg(any(test, feature = "testing"))]
pub const fn size_of_one<S>() -> usize {
    size_of::<(Id, Session<S>)>()
}

#[cfg(test)]
mod tests {
    use super::*;

    const SMALL: Limits = Limits {
        in_all: 4,
        per_address: 2,
        queued_packets: 3,
        queued_bytes: 100,
        sent: 5,
    };

    fn opened(sessions: &mut Sessions<()>, address: &str, now: u64) -> Id {
        sessions.open(counted(address), (), now).expect("a session")
    }

    /// The body of a GET that is answered at once.
    fn now(got: Got) -> String {
        match got {
            Got::Now(parcel) => parcel.text(),
            _ => panic!("not answered at once"),
        }
    }

    fn later(got: Got) -> oneshot::Receiver<Parcel> {
        match got {
            Got::Later(waiting, _) => waiting,
            _ => panic!("it does not wait"),
        }
    }

    #[test]
    fn json_is_checked_as_javascript_does() {
        for good in [
            "1",
            "-0",
            "1.5e-3",
            "0.1E+9",
            "\"\"",
            " [ ] ",
            "{}",
            "{\"a\" : [1 ,2], \"b\":null}",
            "\"\\ud83d\"",
            "\"é\u{2028}\u{7f}\"",
            "[true,false]",
        ] {
            assert!(is_json(good), "{good}");
        }
        for bad in [
            "",
            " ",
            "01",
            "-",
            "1.",
            ".5",
            "1e",
            "+1",
            "NaN",
            "nul",
            "truex",
            "[1,]",
            "[,1]",
            "[1 2]",
            "{\"a\"}",
            "{a:1}",
            "{\"a\":1,}",
            "\"\u{1}\"",
            "\"\n\"",
            "\"\\x\"",
            "\"\\u12g4\"",
            "\"\\u12",
            "\"",
            "\"\\",
            "[",
            "{",
            "{\"a\":",
            "[1]]",
            "'a'",
            "\u{a0}1",
        ] {
            assert!(!is_json(bad), "{bad}");
            assert!(
                serde_json::from_str::<serde_json::Value>(bad).is_err(),
                "{bad}"
            );
        }
        let deep = |n: usize| format!("{}{}", "[".repeat(n), "]".repeat(n));
        assert!(is_json(&deep(MAX_DEPTH)));
        assert!(!is_json(&deep(MAX_DEPTH + 1)));
        assert!(!is_json(&"[".repeat(1_000_000)));
    }

    #[test]
    fn items_keep_the_text_they_were_written_in() {
        assert_eq!(
            elements(" [ 1.50, \"a,]\" ,{\"x\":[1,2]}]").unwrap(),
            ["1.50", "\"a,]\"", "{\"x\":[1,2]}"]
        );
        assert_eq!(elements("[]").unwrap(), [""; 0]);
        assert!(elements("{\"a\":1}").is_none());
        let found = members("{\"a\":{\"b\":2},\"\\u0062\":\"}\",\"a\": 3}").unwrap();
        assert_eq!(member(&found, "a"), Some("3"));
        assert_eq!(member(&found, "b"), Some("\"}\""));
        assert_eq!(member(&found, "c"), None);
        assert!(members("[1]").is_none());
    }

    #[test]
    fn a_new_session_offers_no_upgrade() {
        let mut sessions = Sessions::new(SMALL);
        let id = opened(&mut sessions, "192.0.2.1", 0);
        let text = hello(&id);
        let told: serde_json::Value = serde_json::from_str(&text[1..]).unwrap();
        assert_eq!(told["upgrades"], serde_json::json!([]));
        assert_eq!(told["sid"], id.as_str());
        assert_eq!(id.as_str().len(), 20);
        assert!(id != Id::random().unwrap());
    }

    #[test]
    fn sessions_are_counted_by_address_and_in_all() {
        let mut sessions = Sessions::new(SMALL);
        let open = |sessions: &mut Sessions<()>, address: &str| {
            sessions.open(counted(address), (), 0).map(|_| ())
        };
        // One home's IPv6 network is one address; so is an IPv4 address in either form.
        assert_eq!(open(&mut sessions, "2001:db8:1:2::1"), Ok(()));
        assert_eq!(open(&mut sessions, "2001:db8:1:2:ffff::9"), Ok(()));
        assert_eq!(open(&mut sessions, "2001:db8:1:2::3"), Err(Refusal::Full));
        let mut last = opened(&mut sessions, "192.0.2.1", 0);
        assert_eq!(open(&mut sessions, "::ffff:192.0.2.1"), Ok(()));
        assert_eq!(open(&mut sessions, "192.0.2.77"), Err(Refusal::Full));
        for _ in 0..3 {
            sessions.close(&last, CLOSE);
            sessions.close(&last, CLOSE);
            last = opened(&mut sessions, "192.0.2.1", 0);
        }
        for id in sessions.ids(|_| true) {
            sessions.close(&id, CLOSE);
        }
        assert!(sessions.is_empty() && sessions.addresses.is_empty());
    }

    #[test]
    fn what_is_queued_goes_out_in_one_body() {
        let mut sessions = Sessions::new(SMALL);
        let id = opened(&mut sessions, "192.0.2.1", 0);
        sessions.push(&id, "4a".into());
        sessions.push(&id, "4b".into());
        assert!(sessions.settle().is_empty());
        assert_eq!(now(sessions.get(&id)), "4a\u{1e}4b");
        let mut waiting = later(sessions.get(&id));
        assert!(waiting.try_recv().is_err());
        assert!(matches!(sessions.get(&id), Got::Overlap));
        sessions.push_where(&"4c".into(), |()| true);
        sessions.push(&id, "4d".into());
        assert!(sessions.settle().is_empty());
        assert_eq!(waiting.try_recv().unwrap().text(), "4c\u{1e}4d");
        let mut waiting = later(sessions.get(&id));
        sessions.close(&id, NOOP);
        assert_eq!(waiting.try_recv().unwrap().text(), "6");
        assert!(matches!(sessions.get(&id), Got::Unknown));
        assert_eq!(sessions.start_post(&id), Posting::Unknown);
    }

    #[test]
    fn an_app_that_does_not_fetch_is_dropped() {
        let mut sessions = Sessions::new(SMALL);
        let (slow, large, quick) = (
            opened(&mut sessions, "192.0.2.1", 0),
            opened(&mut sessions, "192.0.2.2", 0),
            opened(&mut sessions, "192.0.2.3", 0),
        );
        for i in 0..4 {
            sessions.push(&slow, "4x".into());
            sessions.push(&quick, "4x".into());
            let dropped = sessions.settle();
            assert_eq!(dropped.len(), usize::from(i == 3));
            assert!(dropped.iter().all(|id| *id == slow));
            now(sessions.get(&quick));
        }
        // One packet of any size, but no second behind it.
        sessions.push(&large, Bytes::from(vec![b'4'; 500]));
        assert!(sessions.settle().is_empty());
        sessions.push(&large, "4x".into());
        assert!(sessions.settle() == [large]);
    }

    #[test]
    fn pings_go_out_and_must_be_answered() {
        let mut sessions = Sessions::new(SMALL);
        let id = opened(&mut sessions, "192.0.2.1", 0);
        sessions.joined(&id);
        assert!(sessions.sweep(PING_EVERY - 1).is_empty());
        let mut waiting = later(sessions.get(&id));
        assert!(sessions.sweep(PING_EVERY).is_empty());
        sessions.settle();
        assert_eq!(waiting.try_recv().unwrap().text(), "2");
        // Answered: the next ping comes 25 s after the answer.
        assert!(sessions.heard(&id, true, PING_EVERY + 100));
        assert!(sessions.sweep(2 * PING_EVERY + 99).is_empty());
        assert!(later(sessions.get(&id)).try_recv().is_err());
        let asked = 2 * PING_EVERY + 100;
        assert!(sessions.sweep(asked).is_empty());
        // Another packet gives it more time, once.
        assert!(sessions.heard(&id, false, asked + 10_000));
        assert!(sessions.heard(&id, false, asked + 15_000));
        assert!(sessions.sweep(asked + PONG_WITHIN).is_empty());
        assert!(sessions.sweep(asked + 10_000 + PONG_WITHIN) == [id]);
    }

    #[test]
    fn a_session_must_join_and_may_not_flood() {
        let mut sessions = Sessions::new(SMALL);
        let id = opened(&mut sessions, "192.0.2.1", 0);
        sessions.heard(&id, true, JOIN_WITHIN - 1);
        assert!(sessions.sweep(JOIN_WITHIN - 1).is_empty());
        assert!(sessions.sweep(JOIN_WITHIN) == [id]);
        let start = JOIN_WITHIN + WINDOW;
        for _ in 0..5 {
            assert!(sessions.heard(&id, false, start));
        }
        assert!(!sessions.heard(&id, false, start + WINDOW - 1));
        assert!(sessions.heard(&id, false, start + WINDOW));
        assert_eq!(sessions.start_post(&id), Posting::Begun);
        assert_eq!(sessions.start_post(&id), Posting::Overlap);
        sessions.end_post(&id);
        assert_eq!(sessions.start_post(&id), Posting::Begun);
    }

    const ROOMY: Limits = Limits {
        in_all: 4,
        per_address: 2,
        queued_packets: 100,
        queued_bytes: 2 * MAX_PAYLOAD,
        sent: 100,
    };

    fn large(letter: u8) -> Bytes {
        Bytes::from(vec![letter; 700_000])
    }

    #[test]
    fn one_answer_is_no_larger_than_a_packet_may_be() {
        let mut sessions = Sessions::new(ROOMY);
        let id = opened(&mut sessions, "192.0.2.1", 0);
        for packet in [large(b'a'), large(b'b'), "4c".into()] {
            sessions.push(&id, packet);
        }
        assert!(sessions.settle().is_empty());
        let first = now(sessions.get(&id));
        assert!(first.len() == 700_000 && first.starts_with('a'));
        let rest = now(sessions.get(&id));
        assert!(rest.starts_with('b') && rest.ends_with("b\u{1e}4c"));
        assert_eq!(rest.len(), 700_003);
        let session = &sessions.all[&id];
        assert!(session.queue.is_empty() && session.queued_bytes == 0);
    }

    #[test]
    fn what_is_under_way_counts_until_it_is_taken() {
        let mut sessions = Sessions::new(ROOMY);
        let id = opened(&mut sessions, "192.0.2.1", 0);
        sessions.joined(&id);
        sessions.push(&id, large(b'a'));
        let Got::Now(parcel) = sessions.get(&id) else {
            panic!("not answered");
        };
        assert_eq!(sessions.all[&id].in_flight(), 700_000);
        // Something small may follow, something large may not.
        sessions.push(&id, "4b".into());
        assert_eq!(now(sessions.get(&id)), "4b");
        sessions.push(&id, large(b'c'));
        assert!(matches!(sessions.get(&id), Got::Overlap));
        // Nor may more be kept than is allowed with it.
        sessions.push(&id, large(b'd'));
        assert!(sessions.settle() == [id]);
        assert_eq!(sessions.all[&id].queued_bytes, 0);
        drop(parcel);
        assert_eq!(sessions.all[&id].in_flight(), 0);
    }

    #[test]
    fn an_answer_nobody_reads_is_given_up() {
        let mut sessions = Sessions::new(ROOMY);
        let id = opened(&mut sessions, "192.0.2.1", 0);
        sessions.joined(&id);
        sessions.push(&id, large(b'a'));
        let Got::Now(parcel) = sessions.get(&id) else {
            panic!("not answered");
        };
        assert!(sessions.sweep(1000).is_empty());
        assert!(sessions.sweep(20_000).is_empty());
        // It took some.
        assert_eq!(parcel.0.load().next().unwrap().len(), PIECE);
        assert!(sessions.sweep(24_000).is_empty());
        assert!(sessions.heard(&id, true, 24_000));
        assert!(sessions.sweep(24_000 + STALLED - 6000).is_empty());
        assert!(sessions.heard(&id, true, 48_000));
        assert!(sessions.sweep(24_000 + STALLED) == [id]);
        assert_eq!(parcel.0.left(), 0);
        assert!(parcel.0.load().is_given_up);
        assert!(parcel.0.load().packets.is_empty());
        assert!(sessions.watched.is_empty());
        // Of a session that has ended too: what it left behind does not stay.
        sessions.close(&id, CLOSE);
        assert!(sessions.is_empty());
    }

    #[test]
    fn the_newest_takes_the_place_of_what_waits() {
        let mut sessions = Sessions::new(SMALL);
        let id = opened(&mut sessions, "192.0.2.1", 0);
        for packet in ["42[\"a\",1]", "42[\"b\"]", "42[\"a\",2]", "42[\"a\",3]"] {
            sessions.push_newest(&id, &packet[..5], packet.into());
        }
        assert!(sessions.settle().is_empty());
        let bytes = sessions.all[&id].queued_bytes;
        let text = now(sessions.get(&id));
        assert_eq!(text, "42[\"b\"]\u{1e}42[\"a\",3]");
        assert_eq!(bytes, text.len() + 1);
    }

    #[test]
    fn the_oldest_that_may_go_makes_room() {
        let mut sessions: Sessions<bool> = Sessions::new(SMALL);
        let open = |sessions: &mut Sessions<bool>, address: &str, may_go, now| {
            sessions.open(counted(address), may_go, now).unwrap()
        };
        let signed_in = open(&mut sessions, "192.0.2.1", false, 0);
        let old = open(&mut sessions, "192.0.2.2", true, 1000);
        let own = open(&mut sessions, "192.0.2.1", true, 2000);
        let who = |sessions: &Sessions<bool>, address: &str, now| {
            sessions.in_the_way(counted(address), now, |may_go| *may_go)
        };
        // There is room, but not for more from this address.
        assert!(who(&sessions, "192.0.2.3", 60_000).is_none());
        assert!(who(&sessions, "192.0.2.1", 60_000) == Some(own));
        assert!(who(&sessions, "192.0.2.1", 2000 + MIN_STAY - 1).is_none());
        open(&mut sessions, "192.0.2.3", true, 3000);
        assert!(who(&sessions, "192.0.2.4", 60_000) == Some(old));
        assert!(old != signed_in);
        // Leaving takes back the right to stay.
        sessions.joined(&old);
        sessions.heard(&old, true, 40_000);
        assert!(!sessions.sweep(47_000).contains(&old));
        sessions.left(&old, 47_000);
        sessions.heard(&old, true, 70_000);
        assert!(sessions.sweep(47_000 + JOIN_WITHIN).contains(&old));
    }
}
