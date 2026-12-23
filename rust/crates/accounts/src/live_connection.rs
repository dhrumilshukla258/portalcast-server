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
//! forgets it when an admin changes it.) What was opened with the admin password's token,
//! behind which no account stands, ends with that token. Nothing else ends because a token ran out: the web
//! app does not ask again with the next one.
//!
//! **What one app can cause others** is bounded: a change of the devices is told once `GATHER` later, as
//! one list that takes the place of one not fetched yet; casts are limited in size and number, and dropped
//! before they fill what is kept for the other app; a device's id can only be taken over by the same account
//! or from the same address (else both stay, and a cast goes to one's own first, then to the older). When
//! all places are taken the oldest app that has not signed in goes.
//!
//! Node sends what only it knows over the control socket (src/services/liveSender.ts):
//!
//! - `POST /live/push {room, event, data}`, or a list of those (`push`). Only the pairs in `Room::of` are
//!   taken, so a mistake there cannot send one user's data to another.
//! - `GET /live/devices` (`devices`): how many there are, and whether anyone follows logs or requests.
//!
//! One lock holds everything, never across a wait, and what apps and Node send is read before it is taken.
//! One task (`keep`) serves all sessions' times.
//!
//! A request here has no line in the access log: it would hold a session's id, and an admin who follows
//! the log would be sent a line for each line. A token that is refused does not count towards a ban, since
//! apps send old ones when they come back.

use crate::body::{self, Body};
use crate::engine_polling::{
    self as engine, CLOSE, Got, Id, Limits, MAX_PAYLOAD, NOOP, Packet, Parcel, Posting, Refusal,
    Said, Sessions,
};
use crate::log::{Feed, Follow};
use crate::route_gate::{Account, Accounts};
use crate::secret::Secret;
use bytes::Bytes;
use http_body_util::{BodyExt, Full};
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
/// How long the database may take to say what an account is.
const ACCOUNT_WITHIN: Duration = Duration::from_secs(5);
/// Changes of the devices within this time are told together.
const GATHER: Duration = Duration::from_secs(1);
/// What one app can send others: the size of a cast, and how many in `CASTS_WITHIN`.
const MAX_CAST: usize = 256 * 1024;
const MAX_CASTS: u32 = 20;
const CASTS_WITHIN: u64 = 10_000;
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
    /// When the token ends, in seconds since 1970; `NEVER` for one that does not.
    until: u32,
}

const NEVER: u32 = u32::MAX;

impl Caller {
    fn is_over(&self, now_s: u64) -> bool {
        self.until != NEVER && u64::from(self.until) < now_s
    }
}

/// What an app says of itself.
#[derive(PartialEq)]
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
    /// Whose it is, and the address it is counted under.
    account: Option<i64>,
    client: IpAddr,
    /// The lower, the longer this session has had this id.
    number: u64,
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
    casts_from: u64,
    casts: u32,
}

impl Seat {
    fn new(peer: IpAddr) -> Seat {
        Seat {
            peer,
            socket: None,
            caller: None,
            waiting: None,
            feeds: [None; 2],
            casts_from: 0,
            casts: 0,
        }
    }

    /// Nobody's: it may go when another needs the place.
    fn is_unsigned(&self) -> bool {
        self.caller.is_none() && self.feeds == [None; 2]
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

/// How the packets of an event start.
fn start_of(name: &str) -> String {
    format!("42[\"{name}\",")
}

fn quoted(text: &str) -> String {
    Value::from(text).to_string()
}

/// `cast_command`, with everything that is passed on.
struct Cast {
    target: String,
    /// The packet up to the name of the sender.
    packet: String,
}

impl Cast {
    /// None: it is for no device, or too large.
    fn read(data: Option<&str>) -> Option<Cast> {
        let members = engine::members(data?)?;
        let target = engine::member(&members, "targetDeviceId").and_then(engine::string)?;
        let mut packet = start_of("receive_cast_command");
        packet.push('{');
        for name in ["command", "payload"] {
            if let Some(value) = engine::member(&members, name) {
                if packet.len() + value.len() > MAX_CAST {
                    return None;
                }
                packet.push_str(&format!("\"{name}\":{value},"));
            }
        }
        Some(Cast { target, packet })
    }
}

/// A packet of an app, read.
enum Asked<'a> {
    Pong,
    /// Without a meaning, at any time.
    Idle,
    Goodbye,
    Broken,
    Join,
    Elsewhere(&'a str),
    Leave,
    // From here on: only for an app that has joined.
    Nothing,
    Register(Named),
    List(&'static str, bool),
    Cast(Cast),
    /// A token, for one of `FEEDS` or (None) to sign in.
    Token(String, Option<usize>),
    Stop(usize),
}

impl<'a> Asked<'a> {
    fn read(packet: Packet<'a>) -> Asked<'a> {
        let text = match packet {
            Packet::Message(text) => text,
            Packet::Pong => return Asked::Pong,
            Packet::Other => return Asked::Idle,
            Packet::Close => return Asked::Goodbye,
            Packet::Broken => return Asked::Broken,
        };
        match Said::read(text) {
            Said::Join => Asked::Join,
            Said::JoinElsewhere(space) => Asked::Elsewhere(space),
            Said::Leave => Asked::Leave,
            Said::Event(name, arguments) => {
                let data = arguments.first().copied();
                Asked::event(&name, data).unwrap_or(Asked::Nothing)
            }
            Said::Nothing => Asked::Nothing,
            Said::Broken => Asked::Broken,
        }
    }

    fn event(name: &str, data: Option<&str>) -> Option<Asked<'a>> {
        let token = |feed| {
            let members = engine::members(data?)?;
            let token = engine::member(&members, "token").and_then(engine::string)?;
            Some(Asked::Token(token, feed))
        };
        match name {
            "register" => Named::read(data).map(Asked::Register),
            "get_receivers" => Some(Asked::List("receivers_list", true)),
            "get_active_devices" => Some(Asked::List("active_devices_list", false)),
            "cast_command" => Cast::read(data).map(Asked::Cast),
            "join_user_room" => token(None),
            _ => {
                if let Some(feed) = FEEDS.iter().position(|(start, _)| *start == name) {
                    return token(Some(feed));
                }
                let feed = FEEDS.iter().position(|(_, stop)| *stop == name)?;
                Some(Asked::Stop(feed))
            }
        }
    }
}

struct Hall {
    sessions: Sessions<Seat>,
    /// In the order JavaScript's Map has them.
    devices: Vec<Device>,
    /// How many devices there have been.
    registered: u64,
    /// The devices are not what everyone was told.
    is_changed: bool,
    changed: Arc<Notify>,
}

impl Hall {
    /// A place for one more app, if need be that of one nobody has signed in on.
    fn open(&mut self, address: IpAddr, peer: IpAddr, now: u64) -> Result<Id, Refusal> {
        let in_the_way = self.sessions.in_the_way(address, now, Seat::is_unsigned);
        if let Some(id) = in_the_way {
            self.close(&id, CLOSE);
        }
        self.sessions.open(address, Seat::new(peer), now)
    }

    /// Does what the packets of one POST ask; what needs a token is left in the answer.
    fn read(&mut self, id: &Id, asked: Vec<Asked>, now: u64) -> Vec<Wish> {
        let mut wishes = Vec::new();
        for asked in asked {
            let is_pong = matches!(asked, Asked::Pong);
            if matches!(asked, Asked::Goodbye) {
                self.close(id, NOOP);
                break;
            }
            let goes_on = self.sessions.heard(id, is_pong, now)
                && self.take(id, asked, now, &mut wishes).is_some();
            if !goes_on {
                self.close(id, CLOSE);
                break;
            }
        }
        self.settle();
        wishes
    }

    /// None: the session is to be closed.
    fn take(&mut self, id: &Id, asked: Asked, now: u64, wishes: &mut Vec<Wish>) -> Option<()> {
        let seat = self.sessions.seat(id)?;
        let joined = seat.socket;
        match asked {
            Asked::Pong | Asked::Idle => {}
            Asked::Goodbye | Asked::Broken => return None,
            Asked::Join => {
                if joined.is_some() {
                    return None;
                }
                let socket = Id::random()?;
                seat.socket = Some(socket);
                self.sessions.joined(id);
                let welcome = format!("40{{\"sid\":\"{}\"}}", socket.as_str());
                self.sessions.push(id, welcome.into());
            }
            Asked::Elsewhere(space) => {
                let refused = format!("44{space},{{\"message\":\"Invalid namespace\"}}");
                self.sessions.push(id, refused.into());
            }
            Asked::Leave => {
                joined?;
                *seat = Seat::new(seat.peer);
                self.sessions.left(id, now);
                self.forget_device(id);
            }
            Asked::Nothing => {
                joined?;
            }
            Asked::Register(named) => {
                joined?;
                if seat.caller.is_some() {
                    self.register(id, named);
                } else {
                    seat.waiting = Some(Box::new(named));
                }
            }
            Asked::List(name, only_receivers) => {
                joined?;
                let caller = seat.caller;
                let list = match caller {
                    Some(caller) => self.list(only_receivers, caller.admin),
                    None => "[]".into(),
                };
                let packet = event(name, &list);
                self.sessions.push_newest(id, &start_of(name), packet);
            }
            Asked::Cast(cast) => {
                joined?;
                self.cast(id, cast, now);
            }
            Asked::Token(token, feed) => wishes.push(Wish {
                socket: joined?,
                token,
                feed,
            }),
            Asked::Stop(feed) => {
                joined?;
                seat.feeds[feed] = None;
                // Also what this same POST started.
                wishes.retain(|wish| wish.feed != Some(feed));
            }
        }
        Some(())
    }

    // ── devices ─────────────────────────────────────────────────────────────────

    fn register(&mut self, id: &Id, named: Named) {
        let Some(client) = self.sessions.address(id) else {
            return;
        };
        let Some(seat) = self.sessions.seat(id) else {
            return;
        };
        let (Some(socket), Some(caller), ip) = (seat.socket, seat.caller, seat.peer) else {
            return;
        };
        let account = caller.user;
        let known = self.devices.iter().find(|device| device.session == *id);
        if known.is_some_and(|known| known.named == named && known.account == account) {
            return;
        }
        let number = known
            .filter(|known| known.named.id == named.id)
            .map(|known| known.number);
        let number = number.unwrap_or_else(|| {
            self.registered += 1;
            self.registered
        });
        // Whom this one takes the place of: who has the same id and may be the same device.
        let is_replaced = |device: &Device| {
            let is_same =
                device.session == *id || device.account == account || device.client == client;
            device.named.id == named.id && is_same
        };
        let others = self.devices.iter().filter(|device| {
            device.account == account && device.session != *id && !is_replaced(device)
        });
        if others.count() >= DEVICES_OF_ONE {
            return;
        }
        self.devices.retain(|device| !is_replaced(device));
        let device = Device {
            session: *id,
            socket,
            named,
            ip,
            account,
            client,
            number,
        };
        // A Map keeps the place of a key that is set again.
        match self.devices.iter_mut().find(|known| known.session == *id) {
            Some(known) => *known = device,
            None => self.devices.push(device),
        }
        self.mark_changed();
    }

    fn forget_device(&mut self, id: &Id) {
        let before = self.devices.len();
        self.devices.retain(|device| device.session != *id);
        if self.devices.len() != before {
            self.mark_changed();
        }
    }

    /// `keep` tells everyone in a moment.
    fn mark_changed(&mut self) {
        self.is_changed = true;
        self.changed.notify_one();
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

    /// The devices as they are now, to everyone signed in, if they are not what was told last.
    fn tell_devices(&mut self) {
        if !std::mem::take(&mut self.is_changed) {
            return;
        }
        for admin in [true, false] {
            let is_told = |seat: &Seat| seat.caller.is_some_and(|caller| caller.admin == admin);
            if self.sessions.any(is_told) {
                for (name, only_receivers) in [
                    ("receivers_updated", true),
                    ("active_devices_updated", false),
                ] {
                    let list = event(name, &self.list(only_receivers, admin));
                    self.sessions
                        .push_newest_where(&start_of(name), &list, is_told);
                }
            }
        }
        let name = "active_user_count";
        let count = event(name, &self.devices.len().to_string());
        let is_told = |seat: &Seat| seat.caller.is_some();
        self.sessions
            .push_newest_where(&start_of(name), &count, is_told);
        self.settle();
    }

    fn cast(&mut self, id: &Id, cast: Cast, now: u64) {
        let Some(seat) = self.sessions.seat(id) else {
            return;
        };
        let Some(caller) = seat.caller else {
            return;
        };
        let with_id = self
            .devices
            .iter()
            .filter(|device| device.named.id == cast.target);
        let Some(target) = with_id
            .min_by_key(|device| (device.account != caller.user, device.number))
            .map(|device| device.session)
        else {
            return;
        };
        if now.saturating_sub(seat.casts_from) >= CASTS_WITHIN {
            seat.casts_from = now;
            seat.casts = 0;
        }
        if seat.casts >= MAX_CASTS {
            return;
        }
        seat.casts += 1;
        let own = self.devices.iter().find(|device| device.session == *id);
        let from = own
            .map(|device| device.named.name.as_str())
            .filter(|name| !name.is_empty())
            .unwrap_or("Unknown Controller");
        let packet = format!("{}\"from\":{}}}]", cast.packet, quoted(from));
        self.sessions.push_if_room(&target, packet.into());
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
        for device in &mut self.devices {
            if device.session == *id {
                device.account = caller.user;
            }
        }
        if !caller.admin {
            // Whoever was here before may have been an admin.
            seat.feeds = [None; 2];
        }
        if let Some(named) = seat.waiting.take() {
            self.register(id, *named);
        }
        if before.is_none() {
            // It has to be told, and the others are with it, as in Node.
            self.mark_changed();
        }
    }

    /// Ends what the admin password's tokens that have run out opened: no account goes on standing for it.
    fn expire(&mut self, now_s: u64) {
        let is_over = |caller: &Option<Caller>| {
            caller.is_some_and(|caller| caller.user.is_none() && caller.is_over(now_s))
        };
        let theirs = self
            .sessions
            .ids(|seat| is_over(&seat.caller) || seat.feeds.iter().any(is_over));
        for id in theirs {
            let Some(seat) = self.sessions.seat(&id) else {
                continue;
            };
            for feed in &mut seat.feeds {
                if is_over(feed) {
                    *feed = None;
                }
            }
            if is_over(&seat.caller) {
                seat.caller = None;
                self.forget_device(&id);
            }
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
                seat.caller = seat
                    .caller
                    .zip(now)
                    .map(|(caller, admin)| Caller { admin, ..caller });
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

    /// This account's sign-ins were ended in that second: what an older token opened ends too.
    fn end_older(&mut self, user: i64, ended_s: u64) {
        let is_older = |caller: &Caller| {
            let made = u64::from(caller.until).saturating_sub(crate::route_gate::ACCESS_S);
            caller.user == Some(user) && (caller.until == NEVER || made <= ended_s)
        };
        let theirs = self
            .sessions
            .ids(|seat| seat.is_user(user) || seat.has_feed_of(user));
        let mut out = Vec::new();
        for id in theirs {
            let Some(seat) = self.sessions.seat(&id) else {
                continue;
            };
            for feed in &mut seat.feeds {
                if feed.as_ref().is_some_and(is_older) {
                    *feed = None;
                }
            }
            if seat.caller.as_ref().is_some_and(is_older) {
                seat.caller = None;
                out.push(id);
            }
        }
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
            crate::log(serde_json::json!({ "event": "live_dropped_slow", "sessions": slow.len() }));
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
    /// Of one POST: with more than this the session ends anyway.
    most_packets: usize,
}

/// Whom a request is from.
#[derive(Clone, Copy)]
pub struct Asker<'a> {
    /// Who connected; admins see it, as in Node.
    pub peer: IpAddr,
    /// The address behind a trusted proxy (security.rs `client_ip`), which the limits count.
    pub client: &'a str,
    /// It gets no new session; those it has go on.
    pub is_banned: bool,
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

const PACKETS: &str = "text/plain; charset=UTF-8";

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

fn packets(parcel: Parcel) -> Response<Body> {
    let mut response = answer(StatusCode::OK, Some(PACKETS), Bytes::new());
    *response.body_mut() = parcel.boxed_unsync();
    response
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
                registered: 0,
                is_changed: false,
                changed: Arc::default(),
            }),
            most_packets: limits.sent as usize + 1,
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

    /// Answers a request under `PATH`, whatever it is: an upgrade to a WebSocket is refused here too.
    pub async fn answer(&self, parts: &Parts, body: Body, from: Asker<'_>) -> Response<Body> {
        let is_cors = !self.origins.is_empty();
        let is_preflight = is_cors && parts.method == Method::OPTIONS;
        let mut response = if is_preflight {
            bare(StatusCode::NO_CONTENT)
        } else {
            self.engine(parts, body, from).await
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

    async fn engine(&self, parts: &Parts, body: Body, from: Asker<'_>) -> Response<Body> {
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
            return self.open(from);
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

    fn open(&self, from: Asker<'_>) -> Response<Body> {
        if from.is_banned {
            return refused(Refusal::Banned);
        }
        let address = engine::counted(from.client);
        let now = self.now();
        let opened = {
            let mut hall = self.hall();
            let opened = hall.open(address, from.peer, now);
            hall.settle();
            opened
        };
        match opened {
            Ok(id) => {
                self.opened.notify_one();
                answer(StatusCode::OK, Some(PACKETS), engine::hello(&id).into())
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
            Got::Now(parcel) => packets(parcel),
            Got::Later(waiting, number) => {
                let mut held = Held {
                    live: self,
                    id,
                    get: Some(number),
                    is_answered: false,
                };
                let parcel = waiting.await;
                held.is_answered = true;
                packets(parcel.unwrap_or_else(|_| Parcel::of(CLOSE)))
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
        let read = tokio::time::timeout(BODY_WITHIN, read_up_to(body, limit)).await;
        let bytes = match read {
            Ok(Read::All(bytes)) => bytes,
            Ok(Read::TooLarge) => {
                held.is_answered = true;
                self.hall().sessions.end_post(&id);
                return bare(StatusCode::PAYLOAD_TOO_LARGE);
            }
            Ok(Read::Broken) | Err(_) => return bare(StatusCode::BAD_REQUEST),
        };
        let text = String::from_utf8_lossy(&bytes);
        let asked: Vec<Asked> = engine::packets(&text)
            .take(self.most_packets)
            .map(Asked::read)
            .collect();
        let wishes = {
            let mut hall = self.hall();
            hall.sessions.end_post(&id);
            hall.read(&id, asked, self.now())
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
        // As `verify` reads it: none, or 0, is no end.
        let until = match payload.get("exp").and_then(Value::as_f64) {
            Some(end) if end != 0.0 => end as u32,
            _ => NEVER,
        };
        let Some(user) = given("userId") else {
            // The admin password's token names no account.
            let admin = payload.get("role")?.as_str()? == "admin";
            return admin.then_some(Caller {
                user: None,
                admin,
                until,
            });
        };
        let user = user.as_i64()?;
        let account = self.account(user).await.ok()??;
        if crate::route_gate::is_over(&payload, account.ended_s) {
            return None;
        }
        if account.active
            && let Some(database) = (self.database)()
        {
            self.accounts.note_use(&payload, database);
        }
        account.active.then(|| Caller {
            user: Some(user),
            admin: account.role == "admin",
            until,
        })
    }

    /// Err: the database did not answer in time.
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
        let loaded = tokio::time::timeout(ACCOUNT_WITHIN, loaded).await;
        loaded.map_err(|_| ())?.map_err(|_| ())?.map_err(|_| ())
    }

    /// Connections stay open for days: looks at every account in use again. Also worth a call when an
    /// admin has changed one (`Accounts::forget`), which then counts at once.
    pub async fn recheck(&self) {
        let users = {
            let mut hall = self.hall();
            hall.expire(crate::time::now_ms() / 1000);
            hall.users()
        };
        for user in users {
            let Ok(account) = self.account(user).await else {
                return; // in a minute again
            };
            let account = account.filter(|account| account.active);
            let ended = account.as_ref().and_then(|account| account.ended_s);
            let now = account.map(|account| account.role == "admin");
            let mut hall = self.hall();
            if let Some(ended) = ended {
                hall.end_older(user, ended);
            }
            hall.standing(user, now);
            hall.settle();
        }
    }

    /// Pings, ends what is over, looks at the accounts again and tells of changed devices; runs as long as
    /// the server. Without a session it sleeps.
    pub async fn keep(self: Arc<Self>) {
        let changed = self.hall().changed.clone();
        let mut checked = self.now();
        let mut tick = tokio::time::Instant::now() + TICK;
        loop {
            let is_empty = self.hall().sessions.is_empty();
            if is_empty {
                self.opened.notified().await;
                checked = self.now();
                tick = tokio::time::Instant::now() + TICK;
            }
            tokio::select! {
                biased;
                () = tokio::time::sleep_until(tick) => {
                    tick = tokio::time::Instant::now() + TICK;
                    let now = self.now();
                    self.hall().sweep(now);
                    if now.saturating_sub(checked) >= RECHECK {
                        checked = now;
                        self.recheck().await;
                    }
                }
                () = changed.notified() => {
                    tokio::time::sleep(GATHER).await;
                    self.hall().tell_devices();
                }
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

enum Read {
    All(Vec<u8>),
    TooLarge,
    Broken,
}

/// Not http_body_util's `Limited`: it asks that the body's error, already a boxed one, turns into a boxed
/// error, and the compiler cannot show that for every lifetime in a future that is spawned.
async fn read_up_to(mut body: Body, limit: usize) -> Read {
    let mut bytes = Vec::new();
    while let Some(frame) = body.frame().await {
        let Ok(frame) = frame else {
            return Read::Broken;
        };
        if let Ok(data) = frame.into_data() {
            if bytes.len() + data.len() > limit {
                return Read::TooLarge;
            }
            bytes.extend_from_slice(&data);
        }
    }
    Read::All(bytes)
}

/// The log and the requests to the provider, as an admin's page follows them.
impl Follow for LiveConnection {
    fn follows(&self, feed: Feed) -> bool {
        let field = match feed {
            Feed::Log => "logging",
            Feed::Requests => "portalMetrics",
        };
        self.devices()[field] == true
    }

    fn push(&self, message: &[u8]) -> bool {
        LiveConnection::push(self, message)
    }
}

#[cfg(test)]
#[path = "live_connection_tests.rs"]
mod tests;
