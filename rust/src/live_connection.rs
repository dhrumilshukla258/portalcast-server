//! The apps' live connection (`/socket.io/`): lists of devices, casting from one to another, and what the
//! server tells apps by itself. It is src/services/SocketService.ts on our own engine_polling.rs;
//! rust/tests/cases/sockets.json is recorded from the real one.
//!
//! **Who is told what.** Nothing is told to or done for an app that has not signed in. Apps connect first
//! and send their login token in `join_user_room`; a device registered before that waits for it.
//!
//! | Told | To |
//! |---|---|
//! | `receivers_updated`, `active_devices_updated`, `active_user_count`, `config_changed` | everyone signed in; the addresses in the two lists only to admins |
//! | `preferences_changed` | that user's own apps |
//! | `receive_cast_command` | the device it is for |
//! | `server_log`, `portal_request` | whoever asked for them with an admin's token |
//!
//! Every account is looked at again each minute: one switched off loses all of this, one no longer an
//! admin's the addresses and the last row. (route_gate.rs `Accounts` keeps an account for a minute, but
//! forgets it when an admin changes it.)
//!
//! Node sends what only it knows over the control socket (src/services/liveSender.ts):
//!
//! - `POST /live/push {room, event, data}`, or a list of those (`push`). Only the pairs in `Room::of` are
//!   taken, so a mistake there cannot send one user's data to another.
//! - `GET /live/devices` (`devices`): how many there are, and whether anyone follows logs or requests.
//!
//! One lock holds everything, never across a wait; one task (`keep`) serves all sessions' times.

#![allow(dead_code)] // wired by the lead

use crate::body::{self, Body, BoxError};
use crate::engine_polling::{
    self as engine, CLOSE, Got, Id, Limits, MAX_PAYLOAD, NOOP, Packet, Posting, Refusal, Said,
    Sessions,
};
use crate::route_gate::{Account, Accounts};
use crate::secret::Secret;
use bytes::Bytes;
use http_body_util::{BodyExt, Full, LengthLimitError, Limited};
use hyper::header::{self, HeaderMap, HeaderValue};
use hyper::http::request::Parts;
use hyper::{Method, Response, StatusCode};
use rusqlite::Connection;
use serde_json::Value;
use std::net::IpAddr;
use std::sync::{Arc, Mutex, MutexGuard, OnceLock, PoisonError};
use std::time::{Duration, Instant};
use tokio::sync::Notify;

pub const PATH: &str = "/socket.io/";
/// The largest message from Node: preferences may be 1 MB, and logs come several together.
pub const MAX_PUSH: usize = 4 * 1024 * 1024;

/// Before it has signed in an app only sends its device and its token.
const MAX_UNSIGNED: usize = 32 * 1024;
const BODY_WITHIN: Duration = Duration::from_secs(30);
const TICK: Duration = Duration::from_secs(1);
const RECHECK: u64 = 60_000;
/// SocketService.ts readDevice, in UTF-16 units.
const MAX_ID: usize = 100;
const MAX_NAME: usize = 200;
/// Every change of a device goes to everyone, so one account may not have any number of them.
const DEVICES_OF_ONE: usize = 50;

/// What admins can follow: the events that start and stop it. `Seat::feeds` has the same order.
const FEEDS: [(&str, &str); 2] = [
    ("start_logging", "stop_logging"),
    ("start_portal_metrics", "stop_portal_metrics"),
];
const LOGS: usize = 0;
const REQUESTS: usize = 1;

/// The database, once it is open.
pub type Database = Box<dyn Fn() -> Option<Arc<Mutex<Connection>>> + Send + Sync>;

// ── who is there ────────────────────────────────────────────────────────────────

/// Who a token stands for.
#[derive(Clone, Copy, Debug, PartialEq)]
struct Caller {
    /// None: signed in with the admin password.
    user: Option<i64>,
    admin: bool,
}

/// What an app says of itself.
struct Named {
    id: String,
    name: String,
    is_receiver: bool,
}

impl Named {
    /// SocketService.ts readDevice.
    fn read(data: Option<&str>) -> Option<Named> {
        let members = engine::members(data?)?;
        let text = |name| engine::member(&members, name).and_then(engine::string);
        let id = text("id").filter(|id| !id.is_empty())?;
        Some(Named {
            id: cut(&id, MAX_ID),
            name: cut(&text("name")?, MAX_NAME),
            is_receiver: text("type").is_some_and(|kind| kind == "receiver"),
        })
    }
}

/// `text.slice(0, units)`, without half a character pair at its end.
fn cut(text: &str, units: usize) -> String {
    let mut used = 0;
    let fits = |c: &char| {
        used += c.len_utf16();
        used <= units
    };
    text.chars().take_while(fits).collect()
}

struct Device {
    session: Id,
    /// The id others see; never the session's.
    socket: Id,
    named: Named,
    ip: IpAddr,
}

/// What a session is, besides its queue.
struct Seat {
    peer: IpAddr,
    /// Set while the app has joined.
    socket: Option<Id>,
    caller: Option<Caller>,
    /// Registered before it signed in.
    waiting: Option<Box<Named>>,
    /// Whose token opened each of `FEEDS`.
    feeds: [Option<Caller>; 2],
}

impl Seat {
    fn new(peer: IpAddr) -> Seat {
        Seat {
            peer,
            socket: None,
            caller: None,
            waiting: None,
            feeds: [None; 2],
        }
    }

    fn is_admin(&self) -> bool {
        self.caller.is_some_and(|caller| caller.admin)
    }

    fn is_user(&self, user: i64) -> bool {
        self.caller.is_some_and(|caller| caller.user == Some(user))
    }

    fn has_feed_of(&self, user: i64) -> bool {
        let mut feeds = self.feeds.iter().flatten();
        feeds.any(|caller| caller.user == Some(user))
    }
}

/// Something an app asked for that takes a look at its token first.
struct Wish {
    /// Whose it was: an app that left meanwhile gets nothing.
    socket: Id,
    token: String,
    /// One of `FEEDS`; None: signing in.
    feed: Option<usize>,
}

fn event(name: &str, data: &str) -> Bytes {
    format!("42[\"{name}\",{data}]").into()
}

fn quoted(text: &str) -> String {
    Value::from(text).to_string()
}

struct Hall {
    sessions: Sessions<Seat>,
    /// In the order JavaScript's Map has them.
    devices: Vec<Device>,
}

impl Hall {
    /// Queues what the packets of one POST lead to; what needs a token is left in the answer.
    fn read(&mut self, id: &Id, body: &str, now: u64) -> Vec<Wish> {
        let mut wishes = Vec::new();
        for packet in engine::packets(body) {
            let is_pong = packet == Packet::Pong;
            let goes_on = self.sessions.heard(id, is_pong, now)
                && match packet {
                    Packet::Message(text) => self.message(id, text, &mut wishes).is_some(),
                    Packet::Pong | Packet::Other => true,
                    Packet::Close => {
                        self.close(id, NOOP);
                        false
                    }
                    Packet::Broken => false,
                };
            if !goes_on {
                self.close(id, CLOSE);
                break;
            }
        }
        self.settle();
        wishes
    }

    /// None: the session is to be closed.
    fn message(&mut self, id: &Id, text: &str, wishes: &mut Vec<Wish>) -> Option<()> {
        let seat = self.sessions.seat(id)?;
        match Said::read(text) {
            Said::Join if seat.socket.is_none() => {
                let socket = Id::random()?;
                seat.socket = Some(socket);
                self.sessions.joined(id);
                let welcome = format!("40{{\"sid\":\"{}\"}}", socket.as_str());
                self.sessions.push(id, welcome.into());
            }
            Said::JoinElsewhere(space) => {
                let refused = format!("44{space},{{\"message\":\"Invalid namespace\"}}");
                self.sessions.push(id, refused.into());
            }
            Said::Leave => {
                seat.socket?;
                *seat = Seat::new(seat.peer);
                self.forget_device(id);
            }
            Said::Event(name, arguments) => {
                let socket = seat.socket?;
                let data = arguments.first().copied();
                self.event(id, socket, &name, data, wishes);
            }
            Said::Nothing => {
                seat.socket?;
            }
            Said::Join | Said::Broken => return None,
        }
        Some(())
    }

    fn event(
        &mut self,
        id: &Id,
        socket: Id,
        name: &str,
        data: Option<&str>,
        wishes: &mut Vec<Wish>,
    ) {
        let mut wish = |feed| {
            let members = data.and_then(engine::members).unwrap_or_default();
            if let Some(token) = engine::member(&members, "token").and_then(engine::string) {
                wishes.push(Wish {
                    socket,
                    token,
                    feed,
                });
            }
        };
        match name {
            "register" => {
                if let Some(named) = Named::read(data) {
                    self.register_or_wait(id, named);
                }
            }
            "get_receivers" => self.answer_list(id, "receivers_list", true),
            "get_active_devices" => self.answer_list(id, "active_devices_list", false),
            "cast_command" => self.cast(id, data),
            "join_user_room" => wish(None),
            _ => {
                if let Some(feed) = FEEDS.iter().position(|(start, _)| *start == name) {
                    wish(Some(feed));
                } else if let Some(feed) = FEEDS.iter().position(|(_, stop)| *stop == name) {
                    // Also what this same POST started.
                    wishes.retain(|wish| wish.feed != Some(feed));
                    if let Some(seat) = self.sessions.seat(id) {
                        seat.feeds[feed] = None;
                    }
                }
            }
        }
    }

    // ── devices ─────────────────────────────────────────────────────────────────

    fn register_or_wait(&mut self, id: &Id, named: Named) {
        let Some(seat) = self.sessions.seat(id) else {
            return;
        };
        if seat.caller.is_some() {
            self.register(id, named);
        } else {
            seat.waiting = Some(Box::new(named));
        }
    }

    fn register(&mut self, id: &Id, named: Named) {
        let Some(seat) = self.sessions.seat(id) else {
            return;
        };
        let (Some(socket), Some(caller), ip) = (seat.socket, seat.caller, seat.peer) else {
            return;
        };
        let of_caller = self
            .sessions
            .ids(|seat| seat.caller.is_some_and(|other| other.user == caller.user));
        let others = self.devices.iter().filter(|device| {
            device.session != *id
                && device.named.id != named.id
                && of_caller.contains(&device.session)
        });
        if others.count() >= DEVICES_OF_ONE {
            return;
        }
        self.devices.retain(|device| device.named.id != named.id);
        let device = Device {
            session: *id,
            socket,
            named,
            ip,
        };
        // A Map keeps the place of a key that is set again.
        match self.devices.iter_mut().find(|known| known.session == *id) {
            Some(known) => *known = device,
            None => self.devices.push(device),
        }
        self.tell_devices();
    }

    fn forget_device(&mut self, id: &Id) {
        let before = self.devices.len();
        self.devices.retain(|device| device.session != *id);
        if self.devices.len() != before {
            self.tell_devices();
        }
    }

    fn list(&self, only_receivers: bool, with_addresses: bool) -> String {
        let shown = self
            .devices
            .iter()
            .filter(|device| device.named.is_receiver || !only_receivers);
        let items: Vec<String> = shown
            .map(|device| {
                let kind = if device.named.is_receiver {
                    "receiver"
                } else {
                    "controller"
                };
                let address = if with_addresses {
                    format!(",\"ip\":\"{}\"", device.ip)
                } else {
                    String::new()
                };
                format!(
                    "{{\"id\":{},\"socketId\":\"{}\",\"name\":{},\"type\":\"{kind}\"{address}}}",
                    quoted(&device.named.id),
                    device.socket.as_str(),
                    quoted(&device.named.name),
                )
            })
            .collect();
        format!("[{}]", items.join(","))
    }

    fn answer_list(&mut self, id: &Id, name: &str, only_receivers: bool) {
        let caller = self.sessions.seat(id).and_then(|seat| seat.caller);
        let list = match caller {
            Some(caller) => self.list(only_receivers, caller.admin),
            None => "[]".into(),
        };
        self.sessions.push(id, event(name, &list));
    }

    /// The devices, to everyone signed in.
    fn tell_devices(&mut self) {
        for admin in [true, false] {
            let is_told = |seat: &Seat| seat.caller.is_some_and(|caller| caller.admin == admin);
            if self.sessions.any(is_told) {
                let receivers = event("receivers_updated", &self.list(true, admin));
                let all = event("active_devices_updated", &self.list(false, admin));
                self.sessions.push_where(&receivers, is_told);
                self.sessions.push_where(&all, is_told);
            }
        }
        let count = event("active_user_count", &self.devices.len().to_string());
        let is_told = |seat: &Seat| seat.caller.is_some();
        self.sessions.push_where(&count, is_told);
    }

    fn cast(&mut self, id: &Id, data: Option<&str>) {
        let is_signed_in = self
            .sessions
            .seat(id)
            .is_some_and(|seat| seat.caller.is_some());
        if !is_signed_in {
            return;
        }
        let Some(members) = data.and_then(engine::members) else {
            return;
        };
        let target = engine::member(&members, "targetDeviceId").and_then(engine::string);
        let Some(target) = self
            .devices
            .iter()
            .find(|device| Some(&device.named.id) == target.as_ref())
            .map(|device| device.session)
        else {
            return;
        };
        let mut command = String::from("{");
        for name in ["command", "payload"] {
            if let Some(value) = engine::member(&members, name) {
                command.push_str(&format!("\"{name}\":{value},"));
            }
        }
        let own = self.devices.iter().find(|device| device.session == *id);
        let from = own
            .map(|device| device.named.name.as_str())
            .filter(|name| !name.is_empty())
            .unwrap_or("Unknown Controller");
        command.push_str(&format!("\"from\":{}}}", quoted(from)));
        self.sessions
            .push(&target, event("receive_cast_command", &command));
    }

    // ── signing in ──────────────────────────────────────────────────────────────

    /// The token of `wish` stands for `caller`.
    fn grant(&mut self, id: &Id, wish: &Wish, caller: Caller) {
        let Some(seat) = self.sessions.seat(id) else {
            return;
        };
        if seat.socket != Some(wish.socket) {
            return;
        }
        if let Some(feed) = wish.feed {
            if caller.admin {
                seat.feeds[feed] = Some(caller);
            }
            return;
        }
        let before = seat.caller.replace(caller);
        if !caller.admin {
            // Whoever was here before may have been an admin.
            seat.feeds = [None; 2];
        }
        if let Some(named) = seat.waiting.take() {
            self.register(id, *named);
        } else if before.is_none() {
            self.tell_devices();
        }
    }

    /// Everyone whose account has to be looked at again.
    fn users(&self) -> Vec<i64> {
        let callers = self
            .sessions
            .seats()
            .flat_map(|seat| seat.feeds.iter().flatten().chain(&seat.caller));
        let mut users: Vec<i64> = callers.filter_map(|caller| caller.user).collect();
        users.sort_unstable();
        users.dedup();
        users
    }

    /// What an account is now: `Some(is an admin's)`, or None when it is gone or switched off.
    fn standing(&mut self, user: i64, now: Option<bool>) {
        let theirs = self
            .sessions
            .ids(|seat| seat.is_user(user) || seat.has_feed_of(user));
        let mut out = Vec::new();
        for id in theirs {
            let Some(seat) = self.sessions.seat(&id) else {
                continue;
            };
            let is_admin = now == Some(true);
            if seat.is_user(user) {
                seat.caller = now.map(|admin| Caller {
                    user: Some(user),
                    admin,
                });
                if !is_admin {
                    seat.feeds = [None; 2];
                }
                if now.is_none() {
                    out.push(id);
                }
            } else if !is_admin {
                for feed in &mut seat.feeds {
                    if feed.is_some_and(|caller| caller.user == Some(user)) {
                        *feed = None;
                    }
                }
            }
        }
        // After all of them are out, so that none is told of the others.
        for id in out {
            self.forget_device(&id);
        }
    }

    // ── sessions ────────────────────────────────────────────────────────────────

    fn close(&mut self, id: &Id, last: &'static str) {
        if self.sessions.close(id, last).is_some() {
            self.forget_device(id);
        }
    }

    /// Sends what is queued; to be called before the lock is given back.
    fn settle(&mut self) {
        loop {
            let slow = self.sessions.settle();
            if slow.is_empty() {
                return;
            }
            crate::front::log(
                serde_json::json!({ "event": "live_dropped_slow", "sessions": slow.len() }),
            );
            for id in slow {
                self.close(&id, CLOSE);
            }
        }
    }

    fn sweep(&mut self, now: u64) {
        for id in self.sessions.sweep(now) {
            self.close(&id, CLOSE);
        }
        self.settle();
    }
}

/// Who a message of Node's is for.
#[derive(Clone, Copy, Debug, PartialEq)]
enum Room {
    SignedIn,
    User(i64),
    Feed(usize),
}

impl Room {
    fn of(room: &str, event: &str) -> Option<Room> {
        Some(match (room, event) {
            ("signed-in", "config_changed") => Room::SignedIn,
            ("logging", "server_log") => Room::Feed(LOGS),
            ("portal-metrics", "portal_request") => Room::Feed(REQUESTS),
            (room, "preferences_changed") => Room::User(room.strip_prefix("user:")?.parse().ok()?),
            _ => return None,
        })
    }

    fn has(self, seat: &Seat) -> bool {
        match self {
            Room::SignedIn => seat.caller.is_some(),
            Room::User(user) => seat.is_user(user),
            Room::Feed(feed) => seat.feeds[feed].is_some(),
        }
    }
}

/// One message of Node's, `{room, event, data}`.
fn message_of_node(text: &str) -> Option<(Room, Bytes)> {
    let members = engine::members(text)?;
    let name = engine::string(engine::member(&members, "event")?)?;
    let room = engine::string(engine::member(&members, "room")?)?;
    let data = engine::member(&members, "data")?;
    Some((Room::of(&room, &name)?, event(&name, data)))
}

// ── requests ────────────────────────────────────────────────────────────────────

pub struct LiveConnection {
    hall: Mutex<Hall>,
    /// The first session is there.
    opened: Notify,
    secret: Arc<OnceLock<Secret>>,
    accounts: Arc<Accounts>,
    database: Database,
    /// The setting `allowedOrigins`: pages elsewhere that may connect. Read at start.
    origins: Vec<String>,
    started: Instant,
}

/// A request under way. Hyper drops it when the app hangs up, and the session ends with it, so that a
/// closed page's device is gone at once.
struct Held<'a> {
    live: &'a LiveConnection,
    id: Id,
    /// The number of the GET; None: a POST.
    get: Option<u32>,
    is_answered: bool,
}

impl Drop for Held<'_> {
    fn drop(&mut self) {
        if self.is_answered {
            return;
        }
        let mut hall = self.live.hall();
        if self
            .get
            .is_none_or(|number| hall.sessions.is_last_get(&self.id, number))
        {
            hall.close(&self.id, CLOSE);
            hall.settle();
        }
    }
}

fn answer(status: StatusCode, kind: Option<&'static str>, text: Bytes) -> Response<Body> {
    let body = Full::new(text).map_err(|never| match never {});
    let mut response = Response::new(body.boxed_unsync());
    *response.status_mut() = status;
    if let Some(kind) = kind {
        let headers = response.headers_mut();
        headers.insert(header::CONTENT_TYPE, HeaderValue::from_static(kind));
        if status == StatusCode::OK {
            let kept = HeaderValue::from_static("no-store");
            headers.insert(header::CACHE_CONTROL, kept);
        }
    }
    response
}

fn packets(text: Bytes) -> Response<Body> {
    answer(StatusCode::OK, Some("text/plain; charset=UTF-8"), text)
}

fn refused(why: Refusal) -> Response<Body> {
    let status = StatusCode::from_u16(why.status()).unwrap_or(StatusCode::BAD_REQUEST);
    answer(status, Some("application/json"), why.json().into())
}

fn bare(status: StatusCode) -> Response<Body> {
    let mut response = Response::new(body::empty());
    *response.status_mut() = status;
    response
}

impl LiveConnection {
    pub fn new(
        secret: Arc<OnceLock<Secret>>,
        accounts: Arc<Accounts>,
        database: Database,
        origins: Vec<String>,
    ) -> LiveConnection {
        LiveConnection::with(secret, accounts, database, origins, Limits::default())
    }

    fn with(
        secret: Arc<OnceLock<Secret>>,
        accounts: Arc<Accounts>,
        database: Database,
        origins: Vec<String>,
        limits: Limits,
    ) -> LiveConnection {
        LiveConnection {
            hall: Mutex::new(Hall {
                sessions: Sessions::new(limits),
                devices: Vec::new(),
            }),
            opened: Notify::new(),
            secret,
            accounts,
            database,
            origins,
            started: Instant::now(),
        }
    }

    fn hall(&self) -> MutexGuard<'_, Hall> {
        self.hall.lock().unwrap_or_else(PoisonError::into_inner)
    }

    /// Milliseconds since the start; no change of the clock ends anyone's session.
    fn now(&self) -> u64 {
        u64::try_from(self.started.elapsed().as_millis()).unwrap_or(u64::MAX)
    }

    /// Answers a request under `PATH`. `peer` is who connected, which admins see (as in Node);
    /// `client` is the address behind a trusted proxy, which the limits count.
    pub async fn answer(
        &self,
        parts: &Parts,
        body: Body,
        peer: IpAddr,
        client: &str,
    ) -> Response<Body> {
        let is_cors = !self.origins.is_empty();
        let is_preflight = is_cors && parts.method == Method::OPTIONS;
        let mut response = if is_preflight {
            bare(StatusCode::NO_CONTENT)
        } else {
            self.engine(parts, body, peer, client).await
        };
        if is_cors {
            self.allow(&parts.headers, is_preflight, response.headers_mut());
        }
        response
    }

    /// The `cors` package as socket.io uses it: only for the listed origins, each named exactly.
    fn allow(&self, asked: &HeaderMap, is_preflight: bool, headers: &mut HeaderMap) {
        if let Some(origin) = asked.get(header::ORIGIN)
            && self
                .origins
                .iter()
                .any(|o| o.as_bytes() == origin.as_bytes())
        {
            headers.insert(header::ACCESS_CONTROL_ALLOW_ORIGIN, origin.clone());
        }
        let vary = if is_preflight {
            let methods = HeaderValue::from_static("GET,POST");
            headers.insert(header::ACCESS_CONTROL_ALLOW_METHODS, methods);
            if let Some(names) = asked.get(header::ACCESS_CONTROL_REQUEST_HEADERS) {
                headers.insert(header::ACCESS_CONTROL_ALLOW_HEADERS, names.clone());
            }
            "Origin, Access-Control-Request-Headers"
        } else {
            "Origin"
        };
        headers.insert(header::VARY, HeaderValue::from_static(vary));
    }

    async fn engine(
        &self,
        parts: &Parts,
        body: Body,
        peer: IpAddr,
        client: &str,
    ) -> Response<Body> {
        let (mut transport, mut version, mut session) = (String::new(), String::new(), None);
        let query = parts.uri.query().unwrap_or("");
        // Given twice, the last one counts.
        for (name, value) in url::form_urlencoded::parse(query.as_bytes()) {
            match &*name {
                "transport" => transport = value.into_owned(),
                "EIO" => version = value.into_owned(),
                "sid" => session = Some(value.into_owned()).filter(|sid| !sid.is_empty()),
                _ => {}
            }
        }
        if transport != "polling" {
            return refused(Refusal::Transport);
        }
        let Some(session) = session else {
            if parts.method != Method::GET {
                return refused(Refusal::HandshakeMethod);
            }
            if version != "4" {
                return refused(Refusal::Protocol);
            }
            return self.open(peer, client);
        };
        let known = Id::read(&session).filter(|id| self.hall().sessions.seat(id).is_some());
        let Some(id) = known else {
            return refused(Refusal::UnknownSession);
        };
        if version != "4" {
            return refused(Refusal::BadRequest);
        }
        match parts.method {
            Method::GET => self.get(id).await,
            Method::POST => self.post(id, &parts.headers, body).await,
            _ => bare(StatusCode::INTERNAL_SERVER_ERROR),
        }
    }

    fn open(&self, peer: IpAddr, client: &str) -> Response<Body> {
        let address = engine::counted(client);
        let now = self.now();
        let opened = self.hall().sessions.open(address, Seat::new(peer), now);
        match opened {
            Ok(id) => {
                self.opened.notify_one();
                packets(engine::hello(&id).into())
            }
            Err(why) => refused(why),
        }
    }

    async fn get(&self, id: Id) -> Response<Body> {
        let got = {
            let mut hall = self.hall();
            let got = hall.sessions.get(&id);
            if matches!(got, Got::Overlap) {
                hall.close(&id, CLOSE);
                hall.settle();
            }
            got
        };
        match got {
            Got::Unknown => refused(Refusal::UnknownSession),
            Got::Overlap => bare(StatusCode::BAD_REQUEST),
            Got::Now(text) => packets(text),
            Got::Later(waiting, number) => {
                let mut held = Held {
                    live: self,
                    id,
                    get: Some(number),
                    is_answered: false,
                };
                let text = waiting.await;
                held.is_answered = true;
                packets(text.unwrap_or_else(|_| CLOSE.into()))
            }
        }
    }

    async fn post(&self, id: Id, headers: &HeaderMap, body: Body) -> Response<Body> {
        let (begun, is_signed_in) = {
            let mut hall = self.hall();
            let begun = hall.sessions.start_post(&id);
            if begun == Posting::Overlap {
                hall.close(&id, CLOSE);
                hall.settle();
            }
            let seat = hall.sessions.seat(&id);
            (begun, seat.is_some_and(|seat| seat.caller.is_some()))
        };
        match begun {
            Posting::Unknown => return refused(Refusal::UnknownSession),
            Posting::Overlap => return bare(StatusCode::BAD_REQUEST),
            Posting::Begun => {}
        }
        let mut held = Held {
            live: self,
            id,
            get: None,
            is_answered: false,
        };
        let kind = headers.get(header::CONTENT_TYPE);
        if kind.is_some_and(|kind| kind.as_bytes() == b"application/octet-stream") {
            return bare(StatusCode::BAD_REQUEST);
        }
        let limit = if is_signed_in {
            MAX_PAYLOAD
        } else {
            MAX_UNSIGNED
        };
        let read = tokio::time::timeout(BODY_WITHIN, Limited::new(body, limit).collect()).await;
        let bytes = match read {
            Ok(Ok(read)) => read.to_bytes(),
            Ok(Err(error)) if is_too_large(&error) => {
                held.is_answered = true;
                self.hall().sessions.end_post(&id);
                return bare(StatusCode::PAYLOAD_TOO_LARGE);
            }
            _ => return bare(StatusCode::BAD_REQUEST),
        };
        let text = String::from_utf8_lossy(&bytes);
        let wishes = {
            let mut hall = self.hall();
            hall.sessions.end_post(&id);
            hall.read(&id, &text, self.now())
        };
        held.is_answered = true;
        // The app sends nothing more before this is answered: what it asks next, it asks signed in.
        for wish in wishes {
            if let Some(caller) = self.identify(&wish.token).await {
                let mut hall = self.hall();
                hall.grant(&id, &wish, caller);
                hall.settle();
            }
        }
        answer(StatusCode::OK, Some("text/html"), "ok".into())
    }

    // ── accounts ────────────────────────────────────────────────────────────────

    /// Who a token stands for now: None for none, one that ended, or an account that was switched off.
    async fn identify(&self, token: &str) -> Option<Caller> {
        let now_s = crate::time::now_ms() / 1000;
        let payload = self.secret.get()?.verify(token, now_s)?;
        let given = |name| payload.get(name).filter(|value| !value.is_null());
        // A refresh token (it has a `type`) only gets a new session.
        if given("type").is_some() {
            return None;
        }
        let Some(user) = given("userId") else {
            // The admin password's token names no account.
            let admin = payload.get("role")?.as_str()? == "admin";
            return admin.then_some(Caller { user: None, admin });
        };
        let user = user.as_i64()?;
        let account = self.account(user).await.ok()??;
        account.active.then(|| Caller {
            user: Some(user),
            admin: account.role == "admin",
        })
    }

    /// Err: the database did not answer.
    async fn account(&self, user: i64) -> Result<Option<Account>, ()> {
        let now = crate::time::now_ms();
        if let Some(account) = self.accounts.cached(user, now) {
            return Ok(account);
        }
        let database = (self.database)().ok_or(())?;
        let accounts = self.accounts.clone();
        let loaded = tokio::task::spawn_blocking(move || {
            let conn = database.lock().unwrap_or_else(PoisonError::into_inner);
            accounts.load(&conn, user, now)
        });
        loaded.await.map_err(|_| ())?.map_err(|_| ())
    }

    /// Connections stay open for days: looks at every account in use again. Also worth a call when an
    /// admin has changed one (`Accounts::forget`), which then counts at once.
    pub async fn recheck(&self) {
        let users = self.hall().users();
        for user in users {
            let Ok(account) = self.account(user).await else {
                return; // in a minute again
            };
            let account = account.filter(|account| account.active);
            let now = account.map(|account| account.role == "admin");
            let mut hall = self.hall();
            hall.standing(user, now);
            hall.settle();
        }
    }

    /// Pings, ends what is over and looks at the accounts again; runs as long as the server. Without a
    /// session it sleeps.
    pub async fn keep(self: Arc<Self>) {
        let mut checked = self.now();
        loop {
            let is_empty = self.hall().sessions.is_empty();
            if is_empty {
                self.opened.notified().await;
                checked = self.now();
            }
            tokio::time::sleep(TICK).await;
            let now = self.now();
            self.hall().sweep(now);
            if now.saturating_sub(checked) >= RECHECK {
                checked = now;
                self.recheck().await;
            }
        }
    }

    // ── Node ────────────────────────────────────────────────────────────────────

    /// `POST /live/push`. False: not of that form, and nothing of it was sent.
    pub fn push(&self, message: &[u8]) -> bool {
        let Some(text) = std::str::from_utf8(message)
            .ok()
            .filter(|text| engine::is_json(text))
        else {
            return false;
        };
        let texts = engine::elements(text).unwrap_or_else(|| vec![text]);
        let messages: Option<Vec<_>> = texts.into_iter().map(message_of_node).collect();
        let Some(messages) = messages else {
            return false;
        };
        let mut hall = self.hall();
        for (room, packet) in messages {
            hall.sessions.push_where(&packet, |seat| room.has(seat));
        }
        hall.settle();
        true
    }

    /// `GET /live/devices`: `{devices, logging, portalMetrics}`; the last two so that Node only sends
    /// log lines and portal requests while someone follows them.
    pub fn devices(&self) -> Value {
        let hall = self.hall();
        let has = |feed| hall.sessions.any(|seat| Room::Feed(feed).has(seat));
        serde_json::json!({
            "devices": hall.devices.len(),
            "logging": has(LOGS),
            "portalMetrics": has(REQUESTS),
        })
    }
}

fn is_too_large(error: &BoxError) -> bool {
    error.is::<LengthLimitError>()
}

#[cfg(test)]
#[path = "live_connection_tests.rs"]
mod tests;
