//! Stream tokens (src/services/StreamTokens.ts), owned here: the random text in every stream link
//! stands for the provider's address and the viewer who asked, which never leave the server.
//!
//! Who holds what
//! - This process owns every token: how long it lives, the network it belongs to, whether it ended
//!   by age. What Rust makes (`mint`) is known here only.
//! - Node still makes most of them, in code that cannot wait, so it makes the random text itself
//!   and hands the entry over at once (`POST /tokens/put`, src/infra/streamTokenOwner.ts). No answer
//!   waits for that. Node keeps the entry until a minute after this process has said it has it.
//! - So a link works from the moment its answer leaves, whichever half gets it: the front door looks
//!   here first and passes what it found on to Node with the request (`header_for_node`). A token
//!   unknown here is not refused here, it is Node's to look up: only when Node does not have it
//!   either is the link invalid. A route answered in Rust must do the same: `Found::Unknown` leaves
//!   the request to Node.
//! - A put is safe to repeat. The entry here wins; only a later last use is taken over, and the
//!   network when none is known yet. What this version cannot hold exactly (a field it does not
//!   know, an odd type) it refuses, and Node keeps that token itself.
//! - Nothing is written to disk: both processes start and stop together, and tokens end with them, as
//!   before. When messages fail while both run, tokens Rust has keep working (they are looked up in
//!   the front door, no message needed) and new ones work from Node until the next try succeeds.
//! - An older Node never puts anything: `header_for_node` then adds nothing. With an older front
//!   door, RUST_LEAVE=tokens, or no front door, Node keeps all tokens as before.
//!
//! - A viewer who is switched off, deleted, given a new password or signed out everywhere by an admin loses their links
//!   and what is open on them (`end_viewer`, `hold`), in both processes; an ordinary sign-out ends none. A link names its viewer by email, or by
//!   number without one (outcome.rs `viewer_labels`).
//!
//! The half that answers a request records its security events (`stream_events::refusal` for routes
//! answered here), so each is counted once. Addresses and tokens are never logged: no type here
//! prints them (no Debug), and refusals name ids to Node only.

use crate::body::Body;
use crate::open_streams::OpenStreams;
use crate::watching::DEFAULT_IDLE_MS;
use hyper::header::HeaderValue;
use hyper::{Method, Response};
use serde_json::{Map, Value};
use sha2::{Digest, Sha256};
use std::collections::{HashMap, HashSet, VecDeque};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex, MutexGuard, PoisonError};

const TTL_MS: u64 = 6 * 60 * 60 * 1000;
/// `brief` tokens: the parts of a live playlist.
const PART_TTL_MS: u64 = 30 * 60 * 1000;
/// How often `sweep` is to be called.
pub const SWEEP_EVERY: std::time::Duration = std::time::Duration::from_secs(10 * 60);
/// Tokens that ended by age, remembered so that a player coming back with one is not taken for
/// someone guessing links. A viewer's whole channel list can end at once (`end_viewer`), on several networks.
const ENDED_MAX: usize = 100_000;
/// The largest body of `POST /tokens/put`; Node sends about 1 MB at a time.
pub const MAX_PUT: usize = 4 * 1024 * 1024;
/// Node reads at most 16 KB of headers and request target together. Past this a request goes on without the entry, and Node
/// asks for it (`POST /tokens/resolve`).
const HEADERS_MAX: usize = 14 * 1024;

/// The one route that takes a stream token and is not read with GET (streamTokenOwner.ts).
const KEPT_SUBTITLE: &str = "/api/v2/subtitles/kept";

/// The header the entry goes to Node in. The front door must remove it from what clients send.
pub const STREAM_HEADER: &str = "x-portalcast-stream";

/// 16 random bytes, 32 hex digits in a link.
#[derive(Clone, Copy, PartialEq, Eq, Hash)]
pub struct Token([u8; 16]);

impl Token {
    fn random() -> Token {
        let mut raw = [0u8; 16];
        getrandom::fill(&mut raw).expect("the system's random source");
        Token(raw)
    }

    /// Exactly as minted: 32 lowercase hex digits.
    pub fn parse(text: &str) -> Option<Token> {
        let digits = text.as_bytes();
        if digits.len() != 32 {
            return None;
        }
        let value = |c: u8| match c {
            b'0'..=b'9' => Some(c - b'0'),
            b'a'..=b'f' => Some(c - b'a' + 10),
            _ => None,
        };
        let mut raw = [0u8; 16];
        for (byte, pair) in raw.iter_mut().zip(digits.as_chunks::<2>().0) {
            *byte = (value(pair[0])? << 4) | value(pair[1])?;
        }
        Some(Token(raw))
    }

    pub fn hex(&self) -> String {
        const DIGITS: &[u8; 16] = b"0123456789abcdef";
        let mut out = String::with_capacity(32);
        for byte in self.0 {
            out.push(char::from(DIGITS[usize::from(byte >> 4)]));
            out.push(char::from(DIGITS[usize::from(byte & 15)]));
        }
        out
    }
}

/// An enum that is one of a few words in Node.
macro_rules! words {
    ($(#[$doc:meta])* $name:ident { $($item:ident = $word:literal),+ }) => {
        $(#[$doc])*
        #[derive(Clone, Copy, PartialEq, Eq, Hash)]
        pub enum $name { $($item),+ }
        impl $name {
            pub fn as_str(self) -> &'static str {
                match self { $($name::$item => $word),+ }
            }
            fn parse(word: &str) -> Option<$name> {
                match word { $($word => Some($name::$item),)+ _ => None }
            }
        }
    };
}
words!(Kind { Live = "live", Movie = "movie", Series = "series" });
words!(ItemType { Movie = "movie", Episode = "episode", Live = "live" });
words!(
    /// What of a playlist a token is for, when it is not the stream itself.
    Part { Playlist = "playlist", Key = "key", File = "file" }
);

/// How to resolve the item again (the admin's "Test" of a broken stream).
#[derive(Clone, PartialEq, Eq, Hash)]
pub struct Resolve {
    pub id: Option<Box<str>>,
    pub series: Option<Box<str>>,
    /// Shared with the token's resource when they are the same text (a channel's).
    pub cmd: Option<Arc<str>>,
}

/// What a token says about its stream, and all that its children take over (inheritTokenMeta):
/// never the resource. Many tokens share one.
#[derive(Clone, Default, PartialEq, Eq, Hash)]
pub struct Meta {
    pub label: Option<Box<str>>,
    pub category: Option<Arc<str>>,
    pub item_id: Option<Box<str>>,
    pub profile_id: Option<i64>,
    pub resolve: Option<Box<Resolve>>,
    /// The token this playback started with; None on that token itself (see `Entry::attempt_id`).
    pub attempt_id: Option<Box<str>>,
    pub kind: Option<Kind>,
    pub item_type: Option<ItemType>,
    pub hideable: Option<bool>,
}

/// What belongs to one token only and is never inherited.
#[derive(Clone, Default, PartialEq)]
pub struct Own {
    /// Which of a live channel's own playlists `/live.m3u8` plays.
    pub variant: Option<Arc<str>>,
    pub part: Option<Part>,
    /// Ends after 30 minutes without use instead of 6 hours.
    pub brief: bool,
    /// For `mint_or_reuse`: the network of the client the link is for (`network_of`). None: the
    /// network is not looked at.
    pub network: Option<Arc<str>>,
}

/// The network a client address stands for: "home", or a public address itself. None: not known.
pub fn network_of(ip: &str) -> Option<Arc<str>> {
    if ip.is_empty() || ip == "unknown" {
        None
    } else if crate::client_ip::is_private_ip(ip) {
        Some("home".into())
    } else {
        Some(ip.into())
    }
}

pub struct Entry {
    /// The provider's address or command. Never for a client, a log or an error text.
    pub resource: Arc<str>,
    pub user: Arc<str>,
    pub referer: Option<Arc<str>>,
    pub meta: Arc<Meta>,
    pub own: Own,
    pub created_at: u64,
    /// The same resource gets this token again (mintOrReuseStreamToken).
    pub stable: bool,
}

impl Entry {
    /// `meta.attemptId ?? (meta.itemId ? token : undefined)`.
    pub fn attempt_id(&self, token: &Token) -> Option<String> {
        attempt_id(&self.meta, token)
    }
}

fn attempt_id(meta: &Meta, token: &Token) -> Option<String> {
    match &meta.attempt_id {
        Some(id) => Some(id.to_string()),
        None => meta
            .item_id
            .as_ref()
            .filter(|id| !id.is_empty())
            .map(|_| token.hex()),
    }
}

/// resolveStreamTokenFor's outcomes.
pub enum Found {
    Entry(Arc<Entry>),
    /// Used from another network than the one it belongs to; the kind for the event's detail.
    WrongNetwork(Option<Kind>),
    /// Ended by age: refused, but nobody is guessing.
    Ended,
    /// Not known here: Node's to look up.
    Unknown,
}

struct Slot {
    entry: Arc<Entry>,
    last_seen: u64,
    /// The first client address that used it.
    first_ip: Option<Arc<str>>,
}

impl Slot {
    fn is_over(&self, now: u64) -> bool {
        let ttl = if self.entry.own.brief {
            PART_TTL_MS
        } else {
            TTL_MS
        };
        now.saturating_sub(self.last_seen) > ttl
    }

    /// The network that used it first keeps it; the home network counts as one.
    fn usable_from(&self, ip: &str) -> bool {
        self.is_of(network_of(ip).as_ref())
    }

    /// Whether it can be used from this network: nothing used it yet, or this one did first.
    fn is_of(&self, network: Option<&Arc<str>>) -> bool {
        match (network, self.first_ip.as_deref().and_then(network_of)) {
            (Some(network), Some(first)) => **network == *first,
            _ => true,
        }
    }
}

type ReuseKey = [u8; 16];

/// What makes two links the same: resource, viewer, part, variant and network (the referer is not
/// in it).
fn reuse_key(resource: &str, user: &str, own: &Own) -> ReuseKey {
    let mut hash = Sha256::new();
    for (i, text) in [
        resource,
        user,
        own.part.map_or("", Part::as_str),
        own.variant.as_deref().unwrap_or(""),
        own.network.as_deref().unwrap_or(""),
    ]
    .into_iter()
    .enumerate()
    {
        if i > 0 {
            hash.update([0]);
        }
        hash.update(text.as_bytes());
    }
    let digest: [u8; 32] = hash.finalize().into();
    let mut key = [0u8; 16];
    key.copy_from_slice(&digest[..16]);
    key
}

#[derive(Default)]
struct Held {
    tokens: HashMap<Token, Slot>,
    ended: HashSet<Token>,
    /// `ended`, oldest first.
    ended_order: VecDeque<Token>,
    /// The token of a resource, and when it was last given out.
    stable: HashMap<ReuseKey, (Token, u64)>,
    /// Equal details and texts are kept once.
    metas: HashSet<Arc<Meta>>,
    texts: HashSet<Arc<str>>,
}

impl Held {
    fn text(&mut self, text: &str) -> Arc<str> {
        if let Some(held) = self.texts.get(text) {
            return held.clone();
        }
        let made: Arc<str> = Arc::from(text);
        self.texts.insert(made.clone());
        made
    }

    fn meta(&mut self, meta: Meta) -> Arc<Meta> {
        if let Some(held) = self.metas.get(&meta) {
            return held.clone();
        }
        let made = Arc::new(meta);
        self.metas.insert(made.clone());
        made
    }

    fn end(&mut self, token: Token) {
        self.tokens.remove(&token);
        if self.ended.insert(token) {
            self.ended_order.push_back(token);
        }
        if self.ended.len() > ENDED_MAX
            && let Some(oldest) = self.ended_order.pop_front()
        {
            self.ended.remove(&oldest);
        }
    }

    fn mint(&mut self, new: Entry) -> Token {
        let token = Token::random();
        self.tokens.insert(
            token,
            Slot {
                last_seen: new.created_at,
                entry: Arc::new(new),
                first_ip: None,
            },
        );
        token
    }
}

#[derive(Default)]
pub struct StreamTokens {
    held: Mutex<Held>,
    /// What is being sent for them.
    open: OpenStreams,
    /// Node has handed tokens over since the start: it reads what the front door passes on.
    node_takes_part: AtomicBool,
    /// There is no Node: a link that is not known here is known nowhere.
    is_alone: AtomicBool,
}

/// How much is held, for the hourly log line.
pub struct Counts {
    pub tokens: usize,
    pub ended: usize,
    pub stable: usize,
    pub metas: usize,
}

/// The resource's text, shared with the details when they hold the same one.
fn shared_resource(resource: &str, meta: &Meta) -> Arc<str> {
    meta.resolve
        .as_ref()
        .and_then(|r| r.cmd.as_ref())
        .filter(|cmd| ***cmd == *resource)
        .map_or_else(|| Arc::from(resource), Arc::clone)
}

impl StreamTokens {
    fn held(&self) -> MutexGuard<'_, Held> {
        self.held.lock().unwrap_or_else(PoisonError::into_inner)
    }

    fn entry(
        held: &mut Held,
        resource: &str,
        user: &str,
        referer: Option<&str>,
        meta: &Arc<Meta>,
        mut own: Own,
        created_at: u64,
    ) -> Entry {
        own.network = own.network.map(|network| held.text(&network));
        Entry {
            resource: shared_resource(resource, meta),
            user: held.text(user),
            referer: referer.map(|r| held.text(r)),
            meta: meta.clone(),
            own,
            created_at,
            stable: false,
        }
    }

    /// mintStreamToken.
    pub fn mint(
        &self,
        resource: &str,
        user: &str,
        referer: Option<&str>,
        meta: &Arc<Meta>,
        own: Own,
        now: u64,
    ) -> Token {
        let mut held = self.held();
        let new = Self::entry(&mut held, resource, user, referer, meta, own, now);
        held.mint(new)
    }

    /// `mint` for a whole channel list: one token for each of these details, in their order, for the
    /// address in their `resolve`. A few hundred at a time, so that streams looked up meanwhile do
    /// not wait for all of them.
    pub fn mint_channels(&self, user: &str, channels: &[&Arc<Meta>], now: u64) -> Vec<Token> {
        const AT_ONCE: usize = 256;
        let mut made = Vec::with_capacity(channels.len());
        for some in channels.chunks(AT_ONCE) {
            let mut held = self.held();
            for meta in some {
                let cmd = meta.resolve.as_ref().and_then(|r| r.cmd.as_deref());
                let (cmd, own) = (cmd.unwrap_or(""), Own::default());
                let new = Self::entry(&mut held, cmd, user, None, meta, own, now);
                made.push(held.mint(new));
            }
        }
        made
    }

    /// mintOrReuseStreamToken: a live playlist's entries keep their links from one refresh to the
    /// next. The first one's referer and details stay. Each network a viewer uses (`own.network`) has
    /// its own; one that another network used first is replaced, and stays valid there.
    pub fn mint_or_reuse(
        &self,
        resource: &str,
        user: &str,
        referer: Option<&str>,
        meta: &Arc<Meta>,
        own: Own,
        now: u64,
    ) -> Token {
        let key = reuse_key(resource, user, &own);
        let mut held = self.held();
        if let Some((token, _)) = held.stable.get(&key).copied()
            && let Some(slot) = held.tokens.get_mut(&token)
            && !slot.is_over(now)
            && slot.is_of(own.network.as_ref())
        {
            slot.last_seen = now;
            held.stable.insert(key, (token, now));
            return token;
        }
        let mut new = Self::entry(&mut held, resource, user, referer, meta, own, now);
        new.stable = true;
        let token = held.mint(new);
        held.stable.insert(key, (token, now));
        token
    }

    /// The details a child of this token gets (a segment, a second playlist, a hand-off).
    pub fn child(&self, token: &Token, entry: &Entry) -> Arc<Meta> {
        if entry.meta.attempt_id.is_some() {
            return entry.meta.clone();
        }
        match entry.attempt_id(token) {
            None => entry.meta.clone(),
            Some(attempt) => self.held().meta(Meta {
                attempt_id: Some(attempt.into()),
                ..(*entry.meta).clone()
            }),
        }
    }

    /// resolveStreamTokenFor: the token's entry for a request from this client address
    /// (Security::client_ip). Its last use is now, also when the network is the wrong one.
    pub fn resolve(&self, token: &Token, ip: &str, now: u64) -> Found {
        self.resolve_slot(token, ip, now).0
    }

    fn resolve_slot(&self, token: &Token, ip: &str, now: u64) -> (Found, Option<Arc<str>>) {
        let mut held = self.held();
        let Some(slot) = held.tokens.get_mut(token) else {
            let found = if held.ended.contains(token) {
                Found::Ended
            } else {
                Found::Unknown
            };
            return (found, None);
        };
        if slot.is_over(now) {
            held.end(*token);
            return (Found::Ended, None);
        }
        slot.last_seen = now;
        if !slot.usable_from(ip) {
            return (Found::WrongNetwork(slot.entry.meta.kind), None);
        }
        let entry = slot.entry.clone();
        let mut first = slot.first_ip.clone();
        if first.is_none() && !ip.is_empty() && ip != "unknown" {
            let ip = held.text(ip);
            first = Some(ip.clone());
            if let Some(slot) = held.tokens.get_mut(token) {
                slot.first_ip = Some(ip);
            }
        }
        (Found::Entry(entry), first)
    }

    /// Whether this link is still one.
    pub fn is_held(&self, token: &Token) -> bool {
        self.held().tokens.contains_key(token)
    }

    /// Whether something plays, whoever sends it: a body is on its way, or a link was asked for (or made) a moment ago.
    /// Between two parts of a playlist nothing is open.
    pub fn are_in_use(&self, now: u64) -> bool {
        let is_new = |last_seen: u64| now.saturating_sub(last_seen) < DEFAULT_IDLE_MS;
        self.open.count() > 0 || self.held().tokens.values().any(|s| is_new(s.last_seen))
    }

    /// Ends the links these viewers (`outcome.rs viewer_labels`) got until `at`, and what is open on them. How many of
    /// each.
    pub fn end_viewer(&self, viewers: &[String], at: u64) -> (usize, usize) {
        let links = {
            let mut held = self.held();
            let theirs: Vec<Token> = held
                .tokens
                .iter()
                .filter(|(_, slot)| slot.entry.created_at <= at)
                .filter(|(_, slot)| viewers.iter().any(|v| **v == *slot.entry.user))
                .map(|(token, _)| *token)
                .collect();
            for token in &theirs {
                held.end(*token);
            }
            theirs.len()
        };
        // After the links: `hold` looks the other way round, so nothing slips between.
        (links, self.open.end(viewers, at))
    }

    /// An answer to a request with this link, so that it ends with its viewer's links; at once when they ended while it
    /// was made.
    pub fn hold(&self, token: &Token, response: Response<Body>) -> Response<Body> {
        if !response.status().is_success() {
            return response;
        }
        let (whose, is_ended) = {
            let held = self.held();
            let slot = held.tokens.get(token);
            let whose = slot.map(|s| (s.entry.user.clone(), s.entry.created_at));
            (whose, held.ended.contains(token))
        };
        // Not known here: Node's own.
        if whose.is_none() && !is_ended {
            return response;
        }
        let (viewer, made_at) = whose.unwrap_or_else(|| (Arc::from(""), 0));
        let (parts, body) = response.into_parts();
        let (body, cutter) = self.open.follow(viewer, made_at, body);
        if !self.is_held(token) {
            cutter.cut();
        }
        Response::from_parts(parts, body)
    }

    /// Ends what is over and forgets what nothing uses; every SWEEP_EVERY.
    pub fn sweep(&self, now: u64) {
        let mut held = self.held();
        // Oldest use first, so that the longest ended are the first forgotten.
        let mut over: Vec<(u64, Token)> = held
            .tokens
            .iter()
            .filter(|(_, slot)| slot.is_over(now))
            .map(|(token, slot)| (slot.last_seen, *token))
            .collect();
        over.sort_by_key(|(last_seen, _)| *last_seen);
        for (_, token) in over {
            held.end(token);
        }
        let Held {
            tokens,
            stable,
            metas,
            texts,
            ..
        } = &mut *held;
        stable.retain(|_, (token, given)| {
            now.saturating_sub(*given) <= TTL_MS && tokens.contains_key(token)
        });
        metas.retain(|meta| Arc::strong_count(meta) > 1);
        texts.retain(|text| Arc::strong_count(text) > 1);
        // A big channel list long gone does not keep its room.
        if tokens.capacity() > 4 * tokens.len() + 4096 {
            let room = 2 * tokens.len();
            tokens.shrink_to(room);
            stable.shrink_to(room);
            metas.shrink_to(room);
        }
    }

    /// The start without Node (alone.rs): links made here are played here, and nobody else has any.
    pub fn go_alone(&self) {
        self.is_alone.store(true, Ordering::Release);
        self.node_takes_part.store(true, Ordering::Release);
    }

    pub fn nobody_else(&self) -> bool {
        self.is_alone.load(Ordering::Acquire)
    }

    /// Node takes part: it plays a link made here.
    pub fn node_takes_part(&self) -> bool {
        self.node_takes_part.load(Ordering::Acquire)
    }

    pub fn counts(&self) -> Counts {
        let held = self.held();
        Counts {
            tokens: held.tokens.len(),
            ended: held.ended.len(),
            stable: held.stable.len(),
            metas: held.metas.len(),
        }
    }

    /// `POST /tokens/put {tokens, seen}`: what Node made, and when it gave known ones out again.
    /// The answer names what it must keep itself (`refused`) and what is no longer here (`missing`).
    /// None: not such a message (400).
    pub fn put(&self, message: &Value) -> Option<Value> {
        let tokens = message.get("tokens")?.as_array()?;
        let seen = message.get("seen")?.as_object()?;
        let mut refused = Vec::new();
        let mut read = Vec::with_capacity(tokens.len());
        for token in tokens {
            match FromNode::read(token) {
                Some(new) => read.push(new),
                // Named by its id when it has one; Node never sends one without.
                None => refused.extend(token.get("id").filter(|id| id.is_string()).cloned()),
            }
        }
        let mut missing = Vec::new();
        let mut held = self.held();
        for new in read {
            Self::take(&mut held, new);
        }
        for (id, at) in seen {
            if let (Some(token), Some(at)) = (Token::parse(id), at.as_u64())
                && let Some(slot) = held.tokens.get_mut(&token)
            {
                slot.last_seen = slot.last_seen.max(at);
                let entry = slot.entry.clone();
                if entry.stable {
                    let key = reuse_key(&entry.resource, &entry.user, &entry.own);
                    held.stable.insert(key, (token, at));
                }
            } else {
                missing.push(Value::from(id.as_str()));
            }
        }
        drop(held);
        self.node_takes_part.store(true, Ordering::Release);
        Some(serde_json::json!({ "refused": refused, "missing": missing }))
    }

    fn take(held: &mut Held, new: FromNode) {
        // A message sent again, or still on its way, does not bring back a link that ended.
        if held.ended.contains(&new.token) {
            return;
        }
        let first_ip = new.first_ip.map(|ip| held.text(&ip));
        if new.stable {
            let key = reuse_key(&new.resource, &new.user, &new.own);
            held.stable.insert(key, (new.token, new.last_seen));
        }
        if let Some(slot) = held.tokens.get_mut(&new.token) {
            slot.last_seen = slot.last_seen.max(new.last_seen);
            if slot.first_ip.is_none() {
                slot.first_ip = first_ip;
            }
            return;
        }
        let meta = new.meta.map_or_else(Meta::default, |mut meta| {
            meta.category = meta.category.map(|c| held.text(&c));
            meta
        });
        let meta = held.meta(meta);
        let mut entry = Self::entry(
            held,
            &new.resource,
            &new.user,
            new.referer.as_deref(),
            &meta,
            new.own,
            new.created_at,
        );
        entry.stable = new.stable;
        held.tokens.insert(
            new.token,
            Slot {
                entry: Arc::new(entry),
                last_seen: new.last_seen,
                first_ip,
            },
        );
    }

    /// `POST /tokens/resolve {token, ip}`: for a request that reached Node without the header.
    pub fn answer_resolve(&self, message: &Value, now: u64) -> Option<Value> {
        let id = message.get("token")?.as_str()?;
        let ip = message.get("ip")?.as_str()?;
        Some(self.verdict(&Token::parse(id)?, ip, now))
    }

    /// What Node reads (streamTokenOwner.ts verdictOf).
    fn verdict(&self, token: &Token, ip: &str, now: u64) -> Value {
        let id = token.hex();
        match self.resolve_slot(token, ip, now) {
            (Found::Entry(entry), first_ip) => {
                let entry = to_node(token, &entry, now, first_ip.as_deref());
                serde_json::json!({ "id": id, "is": "found", "entry": entry })
            }
            (Found::WrongNetwork(kind), _) => {
                serde_json::json!({ "id": id, "is": "wrong", "kind": kind.map(Kind::as_str) })
            }
            (Found::Ended, _) => serde_json::json!({ "id": id, "is": "ended" }),
            (Found::Unknown, _) => serde_json::json!({ "id": id, "is": "unknown" }),
        }
    }

    /// The `x-portalcast-stream` header for a request that goes on to Node: this start's front door
    /// token, a dot, and what is known of the stream token the request names. `taken`: the bytes of its
    /// other headers. None: it names none, Node does not take part, or there is no room.
    ///
    /// Only for requests the gates let through: resolving counts as a use.
    pub fn header_for_node(
        &self,
        request: &RequestLine<'_>,
        front_token: &HeaderValue,
        ip: &str,
        taken: usize,
        now: u64,
    ) -> Option<HeaderValue> {
        if !self.node_takes_part.load(Ordering::Acquire) {
            return None;
        }
        let token = request.token()?;
        let verdict = self.verdict(&token, ip, now).to_string();
        let front = front_token.as_bytes();
        // Node counts the request's target with its headers.
        let taken = taken + request.path.len() + 1 + request.query.map_or(0, str::len);
        if taken + STREAM_HEADER.len() + front.len() + verdict.len() + 8 > HEADERS_MAX {
            return None;
        }
        let mut value = Vec::with_capacity(front.len() + 1 + verdict.len());
        value.extend_from_slice(front);
        value.push(b'.');
        value.extend_from_slice(verdict.as_bytes());
        let mut value = HeaderValue::from_bytes(&value).ok()?;
        value.set_sensitive(true);
        Some(value)
    }
}

/// The parts of a request that name a stream token.
pub struct RequestLine<'a> {
    pub method: &'a Method,
    /// As the client sent it.
    pub path: &'a str,
    pub query: Option<&'a str>,
}

impl RequestLine<'_> {
    /// `/player/{token}.ts`, or `t` on every other route that takes one. None also for a text no
    /// token has, and for `t` given twice (a list in hapi): Node finds nothing for it either.
    pub fn token(&self) -> Option<Token> {
        let read = *self.method == Method::GET || *self.method == Method::HEAD;
        if !read && !(*self.method == Method::POST && self.path == KEPT_SUBTITLE) {
            return None;
        }
        if let Some(name) = self.path.strip_prefix("/player/") {
            return Token::parse(name.strip_suffix(".ts").unwrap_or(name));
        }
        if !(self.path.starts_with("/api/")
            || self.path == "/live.m3u8"
            || self.path == "/portal/proxy")
        {
            return None;
        }
        let mut named =
            url::form_urlencoded::parse(self.query?.as_bytes()).filter(|(name, _)| name == "t");
        let (_, first) = named.next()?;
        if named.next().is_some() {
            return None;
        }
        Token::parse(&first)
    }
}

/// One entry of `POST /tokens/put`: a StreamTokenEntry with its id.
struct FromNode {
    token: Token,
    resource: String,
    user: String,
    referer: Option<String>,
    meta: Option<Meta>,
    own: Own,
    created_at: u64,
    last_seen: u64,
    first_ip: Option<String>,
    stable: bool,
}

/// A text, or nothing (null counts as absent: Node reads both with `??`). None: another type.
fn text(value: &Value) -> Option<Option<&str>> {
    match value {
        Value::Null => Some(None),
        Value::String(s) => Some(Some(s)),
        _ => None,
    }
}

fn flag(value: &Value) -> Option<Option<bool>> {
    match value {
        Value::Null => Some(None),
        Value::Bool(b) => Some(Some(*b)),
        _ => None,
    }
}

/// One of the words of an enum, or nothing.
macro_rules! word {
    ($of:ident, $value:expr) => {
        match text($value)? {
            None => None,
            Some(word) => Some($of::parse(word)?),
        }
    };
}

impl FromNode {
    /// None: something in it cannot be held exactly.
    fn read(value: &Value) -> Option<FromNode> {
        let fields = value.as_object()?;
        let mut meta = Meta::default();
        let mut own = Own::default();
        let (mut token, mut resource, mut user) = (None, None, None);
        let (mut referer, mut first_ip) = (None, None);
        let (mut created_at, mut last_seen) = (None, None);
        let mut stable = false;
        for (name, v) in fields {
            match name.as_str() {
                "id" => token = Some(Token::parse(v.as_str()?)?),
                "resource" => resource = Some(v.as_str()?.to_string()),
                "userLabel" => user = Some(v.as_str()?.to_string()),
                "referer" => referer = text(v)?.map(String::from),
                "firstIp" => first_ip = text(v)?.map(String::from),
                "createdAt" => created_at = Some(v.as_u64()?),
                "lastSeen" => last_seen = Some(v.as_u64()?),
                "network" => own.network = text(v)?.map(Arc::from),
                "stable" => stable = flag(v)?.unwrap_or(false),
                "part" => own.part = word!(Part, v),
                "variant" => own.variant = text(v)?.map(Arc::from),
                "brief" => own.brief = flag(v)?.unwrap_or(false),
                "kind" => meta.kind = word!(Kind, v),
                "label" => meta.label = text(v)?.map(Box::from),
                "category" => meta.category = text(v)?.map(Arc::from),
                "itemType" => meta.item_type = word!(ItemType, v),
                "itemId" => meta.item_id = text(v)?.map(Box::from),
                "profileId" => {
                    meta.profile_id = match v {
                        Value::Null => None,
                        id => Some(id.as_i64()?),
                    }
                }
                "hideable" => meta.hideable = flag(v)?,
                "resolve" => {
                    meta.resolve = match v {
                        Value::Null => None,
                        resolve => Some(Box::new(read_resolve(resolve)?)),
                    }
                }
                "attemptId" => meta.attempt_id = text(v)?.map(Box::from),
                _ => return None,
            }
        }
        let token = token?;
        // The token's own id is what it has without one: the details stay equal to others'.
        if let Some(attempt) = &meta.attempt_id
            && Token::parse(attempt) == Some(token)
            && meta.item_id.as_ref().is_some_and(|id| !id.is_empty())
        {
            meta.attempt_id = None;
        }
        Some(FromNode {
            token,
            resource: resource?,
            user: user?,
            referer,
            meta: (meta != Meta::default()).then_some(meta),
            own,
            created_at: created_at?,
            last_seen: last_seen?,
            first_ip,
            stable,
        })
    }
}

/// Stored as it is with a failure, so a null in it is not the same as nothing.
fn read_resolve(value: &Value) -> Option<Resolve> {
    let mut resolve = Resolve {
        id: None,
        series: None,
        cmd: None,
    };
    for (name, v) in value.as_object()? {
        let v = v.as_str()?;
        match name.as_str() {
            "id" => resolve.id = Some(v.into()),
            "series" => resolve.series = Some(v.into()),
            "cmd" => resolve.cmd = Some(v.into()),
            _ => return None,
        }
    }
    Some(resolve)
}

/// The details as Node's StreamTokenMeta, without what is absent.
pub fn meta_json(meta: &Meta, attempt_id: Option<String>) -> Map<String, Value> {
    let mut out = Map::new();
    let mut put = |name: &str, value: Option<Value>| {
        if let Some(value) = value {
            out.insert(name.into(), value);
        }
    };
    put("kind", meta.kind.map(|k| k.as_str().into()));
    put("label", meta.label.as_deref().map(Value::from));
    put("category", meta.category.as_deref().map(Value::from));
    put("itemType", meta.item_type.map(|t| t.as_str().into()));
    put("itemId", meta.item_id.as_deref().map(Value::from));
    put("profileId", meta.profile_id.map(Value::from));
    put("hideable", meta.hideable.map(Value::from));
    put(
        "resolve",
        meta.resolve.as_ref().map(|r| {
            let mut resolve = Map::new();
            for (name, value) in [
                ("id", r.id.as_deref()),
                ("series", r.series.as_deref()),
                ("cmd", r.cmd.as_deref()),
            ] {
                if let Some(value) = value {
                    resolve.insert(name.into(), value.into());
                }
            }
            Value::Object(resolve)
        }),
    );
    put("attemptId", attempt_id.map(Value::from));
    out
}

/// A StreamTokenEntry, as Node reads it.
fn to_node(token: &Token, entry: &Entry, last_seen: u64, first_ip: Option<&str>) -> Value {
    let mut out = meta_json(&entry.meta, entry.attempt_id(token));
    let mut put = |name: &str, value: Option<Value>| {
        if let Some(value) = value {
            out.insert(name.into(), value);
        }
    };
    put("resource", Some(Value::from(&*entry.resource)));
    put("userLabel", Some(Value::from(&*entry.user)));
    put("referer", entry.referer.as_deref().map(Value::from));
    put("part", entry.own.part.map(|p| p.as_str().into()));
    put("variant", entry.own.variant.as_deref().map(Value::from));
    put("brief", entry.own.brief.then(|| true.into()));
    put("stable", entry.stable.then(|| true.into()));
    put("network", entry.own.network.as_deref().map(Value::from));
    put("createdAt", Some(entry.created_at.into()));
    put("lastSeen", Some(last_seen.into()));
    put("firstIp", first_ip.map(Value::from));
    Value::Object(out)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::security::{Gate, Security};
    use crate::settings::Settings;
    use crate::stream_events::refusal;

    const CASES: &str = include_str!("../../../tests/cases/stream-tokens.json");

    fn str_of<'a>(v: &'a Value, key: &str) -> Option<&'a str> {
        v.get(key).and_then(Value::as_str)
    }

    /// The recorded details as Rust callers give them.
    fn given(meta: &Value) -> (Meta, Own) {
        let mut whole = meta.as_object().cloned().unwrap_or_default();
        whole.insert("id".into(), "0".repeat(32).into());
        whole.insert("resource".into(), "".into());
        whole.insert("userLabel".into(), "".into());
        whole.insert("createdAt".into(), 0.into());
        whole.insert("lastSeen".into(), 0.into());
        let read = FromNode::read(&Value::Object(whole));
        let read = read.unwrap_or_else(|| panic!("details not read: {meta}"));
        (read.meta.unwrap_or_default(), read.own)
    }

    /// Recorded names stand for tokens, which are random.
    struct Names(HashMap<String, Token>);

    impl Names {
        /// The value with every `$name` replaced by its token.
        fn fill(&self, value: &Value) -> Value {
            let mut text = value.to_string();
            let mut names: Vec<_> = self.0.iter().collect();
            names.sort_by_key(|(name, _)| std::cmp::Reverse(name.len()));
            for (name, token) in names {
                text = text.replace(&format!("${name}$"), &token.hex());
            }
            serde_json::from_str(&text).unwrap()
        }
    }

    enum Minted {
        /// By `mint` and `mint_or_reuse`.
        Here,
        /// By Node: every new token comes in a put, twice.
        ByNode,
    }

    /// Replays the recorded steps; gives how many there were.
    fn replay(cases: &Value, how: &Minted) -> usize {
        let tokens = StreamTokens::default();
        let mut names = Names(HashMap::new());
        let steps = cases["steps"].as_array().unwrap();
        for (i, step) in steps.iter().enumerate() {
            let now = step["now"].as_u64().unwrap();
            let what = format!("step {i}: {step}");
            match step["op"].as_str().unwrap() {
                "mint" => {
                    let name = step["token"].as_str().unwrap();
                    let known = names.0.get(name).copied();
                    let entry = &step["entry"];
                    let stable = step["reuse"] == true;
                    let network = str_of(step, "ip")
                        .and_then(|ip| network_of(&crate::client_ip::normalize(ip)));
                    let (resource, user) = (
                        str_of(step, "resource").unwrap(),
                        str_of(step, "user").unwrap(),
                    );
                    let token = match how {
                        Minted::Here => {
                            let (meta, mut own) = given(&names.fill(&step["meta"]));
                            own.network = network;
                            let (referer, meta) = (str_of(step, "referer"), Arc::new(meta));
                            if stable {
                                tokens.mint_or_reuse(resource, user, referer, &meta, own, now)
                            } else {
                                tokens.mint(resource, user, referer, &meta, own, now)
                            }
                        }
                        Minted::ByNode => {
                            let token = known.unwrap_or_else(Token::random);
                            names.0.insert(name.into(), token);
                            let message = match known {
                                Some(token) => {
                                    serde_json::json!({"tokens": [], "seen": {token.hex(): now}})
                                }
                                None => {
                                    let mut new = names.fill(entry);
                                    new["id"] = token.hex().into();
                                    serde_json::json!({"tokens": [new], "seen": {}})
                                }
                            };
                            for _ in 0..2 {
                                assert_eq!(
                                    tokens.put(&message).unwrap(),
                                    serde_json::json!({"refused": [], "missing": []}),
                                    "{what}"
                                );
                            }
                            token
                        }
                    };
                    if let Some(known) = known {
                        assert!(known == token, "the same link again, {what}");
                    } else {
                        names.0.insert(name.into(), token);
                    }
                    let held = tokens.held();
                    let slot = &held.tokens[&token];
                    let have = to_node(
                        &token,
                        &slot.entry,
                        slot.last_seen,
                        slot.first_ip.as_deref(),
                    );
                    assert_eq!(have, names.fill(entry), "{what}");
                }
                "child" => {
                    let token = names.0[step["of"].as_str().unwrap()];
                    let entry = tokens.held().tokens[&token].entry.clone();
                    let meta = tokens.child(&token, &entry);
                    assert_eq!(
                        Value::Object(meta_json(&meta, attempt_id(&meta, &token))),
                        names.fill(&step["meta"]),
                        "{what}"
                    );
                }
                "resolve" => {
                    let token = match step["token"].as_str() {
                        Some(name) => names.0[name],
                        None => Token::random(),
                    };
                    // As Security::client_ip gives it.
                    let ip = &crate::client_ip::normalize(step["ip"].as_str().unwrap());
                    let verdict = tokens.verdict(&token, ip, now);
                    assert_eq!(verdict["is"], step["is"], "{what}");
                    if verdict["is"] == "found" {
                        assert_eq!(verdict["entry"], names.fill(&step["entry"]), "{what}");
                    }
                    // What the route records when it refuses.
                    let found = tokens.resolve(&token, ip, now);
                    let events: Vec<Value> = refusal(&found, "/api/proxy/stream", ip, None)
                        .into_iter()
                        .map(|e| serde_json::json!({"kind": e.kind, "ip": e.ip, "path": e.path, "detail": e.detail}))
                        .collect();
                    assert_eq!(Value::Array(events), step["events"], "{what}");
                }
                "sweep" => {
                    tokens.sweep(now);
                    let c = tokens.counts();
                    assert_eq!(
                        serde_json::json!({"tokens": c.tokens, "ended": c.ended, "stable": c.stable}),
                        step["counts"],
                        "{what}"
                    );
                }
                op => panic!("unknown step {op}"),
            }
        }
        steps.len()
    }

    #[test]
    fn recorded_steps_minted_here_and_by_node() {
        let cases: Value = serde_json::from_str(CASES).unwrap();
        assert!(replay(&cases, &Minted::Here) >= 100);
        assert!(replay(&cases, &Minted::ByNode) >= 100);
    }

    #[test]
    fn refused_links_ban_nobody() {
        let cases: Value = serde_json::from_str(CASES).unwrap();
        for case in cases["bans"].as_array().unwrap() {
            let security = Security::new(Settings::defaults());
            let ip = case["ip"].as_str().unwrap();
            let found = match case["is"].as_str().unwrap() {
                "unknown" => Found::Unknown,
                "ended" => Found::Ended,
                _ => Found::WrongNetwork(Some(Kind::Live)),
            };
            let mut banned_after = None;
            for n in 1..=case["tries"].as_u64().unwrap() {
                if let Some(event) = refusal(&found, "/api/proxy/stream", ip, None) {
                    security.record(event);
                }
                if security.gate("GET", "/api/x", "/api/x", None, ip) == Gate::Banned {
                    banned_after = Some(n);
                    break;
                }
            }
            assert_eq!(
                serde_json::json!(banned_after),
                case["bannedAfter"],
                "{case}"
            );
        }
    }

    fn new_token(id: Token, more: &Value) -> Value {
        let mut token = serde_json::json!({
            "id": id.hex(), "resource": "http://a.invalid/1", "userLabel": "v", "createdAt": 1000, "lastSeen": 1000,
        });
        for (name, value) in more.as_object().unwrap() {
            token[name] = value.clone();
        }
        token
    }

    fn put(tokens: &StreamTokens, new: &[Value], seen: &Value) -> Value {
        let message = serde_json::json!({"tokens": new, "seen": seen});
        tokens.put(&message).unwrap()
    }

    #[test]
    fn a_link_that_ended_is_not_taken_again() {
        let tokens = StreamTokens::default();
        let id = Token::random();
        let new = [new_token(id, &serde_json::json!({}))];
        put(&tokens, &new, &serde_json::json!({}));
        assert_eq!(tokens.end_viewer(&["v".to_string()], 2000).0, 1);
        put(&tokens, &new, &serde_json::json!({}));
        assert!(matches!(tokens.resolve(&id, "", 1001), Found::Ended));
        assert_eq!(tokens.counts().tokens, 0);
    }

    #[test]
    fn the_longest_ended_are_forgotten_first() {
        let tokens = StreamTokens::default();
        let ids: Vec<Token> = (0..=ENDED_MAX).map(|_| Token::random()).collect();
        for (i, chunk) in ids.chunks(1000).enumerate() {
            let at = 1000 + i;
            let new: Vec<Value> = chunk
                .iter()
                .map(|id| new_token(*id, &serde_json::json!({"lastSeen": at})))
                .collect();
            put(&tokens, &new, &serde_json::json!({}));
        }
        let last = ids[ENDED_MAX];
        tokens.sweep(TTL_MS + 100_000);
        assert_eq!(tokens.counts().ended, ENDED_MAX);
        assert_eq!(tokens.counts().tokens, 0);
        assert!(matches!(tokens.resolve(&last, "", 1), Found::Ended));
        let forgotten = ids[..1000]
            .iter()
            .filter(|id| matches!(tokens.resolve(id, "", 1), Found::Unknown));
        assert_eq!(forgotten.count(), 1);
    }

    fn link(tokens: &StreamTokens, viewer: &str, at: u64) -> Token {
        let meta = Arc::new(Meta::default());
        tokens.mint(
            "http://a.invalid/1",
            viewer,
            None,
            &meta,
            Own::default(),
            at,
        )
    }

    /// Ten bytes and then nothing, for ever: a film whose app has paused. The other end is closed with it.
    fn endless() -> (Response<Body>, tokio::sync::oneshot::Receiver<()>) {
        struct Endless(bool, Option<tokio::sync::oneshot::Sender<()>>);
        impl hyper::body::Body for Endless {
            type Data = bytes::Bytes;
            type Error = crate::body::BoxError;
            fn poll_frame(
                mut self: std::pin::Pin<&mut Self>,
                _: &mut std::task::Context<'_>,
            ) -> std::task::Poll<Option<Result<hyper::body::Frame<bytes::Bytes>, Self::Error>>>
            {
                if std::mem::replace(&mut self.0, true) {
                    return std::task::Poll::Pending;
                }
                let ten = bytes::Bytes::from_static(b"0123456789");
                std::task::Poll::Ready(Some(Ok(hyper::body::Frame::data(ten))))
            }
        }
        impl Drop for Endless {
            fn drop(&mut self) {
                let _ = self.1.take().map(|gone| gone.send(()));
            }
        }
        let (gone, is_gone) = tokio::sync::oneshot::channel();
        let body = http_body_util::BodyExt::boxed_unsync(Endless(false, Some(gone)));
        (Response::new(body), is_gone)
    }

    /// Only this viewer's, only what they got until then; what is open breaks off, also when nobody reads it.
    #[tokio::test]
    async fn a_viewers_links_end_with_what_is_open_on_them() {
        use http_body_util::BodyExt;
        let tokens = StreamTokens::default();
        let (theirs, others) = (link(&tokens, "a@b", 5), link(&tokens, "c@d", 5));
        let numbered = link(&tokens, "user:7", 5);
        let (film, mut is_gone) = endless();
        let mut film = tokens.hold(&theirs, film).into_body();
        let (paused, mut paused_is_gone) = endless();
        let paused = tokens.hold(&numbered, paused);
        let (other, mut other_is_gone) = endless();
        let mut other = tokens.hold(&others, other).into_body();
        assert!(film.frame().await.unwrap().is_ok());
        assert!(other.frame().await.unwrap().is_ok());
        let later = link(&tokens, "a@b", 20);

        let waiting = tokio::spawn(async move {
            let broken = film.frame().await.unwrap().is_err();
            (broken, film.frame().await.is_none())
        });
        tokio::task::yield_now().await;
        let whose = ["a@b".to_string(), "user:7".to_string()];
        assert_eq!(tokens.end_viewer(&whose, 10), (2, 2));
        assert_eq!(waiting.await.unwrap(), (true, true));
        assert!(is_gone.try_recv().is_ok() && paused_is_gone.try_recv().is_ok());
        assert!(other_is_gone.try_recv().is_err());
        // Nobody is guessing links with an ended one.
        assert!(matches!(tokens.resolve(&theirs, "", 11), Found::Ended));
        assert!(matches!(tokens.resolve(&others, "", 11), Found::Entry(_)));
        assert!(matches!(tokens.resolve(&later, "", 21), Found::Entry(_)));
        // What is over takes its own line out.
        drop((other, paused));
        assert_eq!(tokens.open.count(), 0);
    }

    /// Node sends some streams itself: they are known by their links and by what is open on them.
    #[tokio::test]
    async fn a_stream_is_in_use_whoever_sends_it() {
        let tokens = StreamTokens::default();
        assert!(!tokens.are_in_use(5));
        let film = link(&tokens, "a@b", 5);
        let late = 5 + DEFAULT_IDLE_MS;
        assert!(tokens.are_in_use(late - 1));
        assert!(!tokens.are_in_use(late));
        // Its next part is asked for.
        assert!(matches!(tokens.resolve(&film, "", late), Found::Entry(_)));
        assert!(tokens.are_in_use(late + 1));
        // One long body, asked for once.
        let (body, _is_gone) = endless();
        let body = tokens.hold(&film, body);
        assert!(tokens.are_in_use(late * 10));
        drop(body);
        assert!(!tokens.are_in_use(late * 10));
    }

    /// The provider answered only after the links had ended; a refusal goes out as it is.
    #[tokio::test]
    async fn an_answer_that_comes_too_late_is_ended() {
        use http_body_util::BodyExt;
        let tokens = StreamTokens::default();
        let theirs = link(&tokens, "a@b", 5);
        tokens.end_viewer(&["a@b".to_string()], 10);
        let (film, mut is_gone) = endless();
        let mut film = tokens.hold(&theirs, film).into_body();
        assert!(is_gone.try_recv().is_ok());
        assert!(film.frame().await.unwrap().is_err());
        let (mut refused, _is_gone) = endless();
        *refused.status_mut() = hyper::StatusCode::UNAUTHORIZED;
        let mut refused = tokens.hold(&theirs, refused).into_body();
        assert!(refused.frame().await.unwrap().is_ok());
    }

    #[test]
    fn a_put_changes_only_the_time_and_an_unknown_network() {
        let tokens = StreamTokens::default();
        let id = Token::random();
        let none = serde_json::json!({});
        put(
            &tokens,
            &[new_token(id, &serde_json::json!({"label": "One"}))],
            &none,
        );
        // Used in Node before it got here: the network comes with it.
        let pinned =
            serde_json::json!({"label": "Two", "firstIp": "203.0.113.1", "lastSeen": 5000});
        put(&tokens, &[new_token(id, &pinned)], &none);
        let other = serde_json::json!({"firstIp": "203.0.113.2", "lastSeen": 2000});
        put(&tokens, &[new_token(id, &other)], &none);
        {
            let held = tokens.held();
            let slot = &held.tokens[&id];
            assert_eq!(slot.entry.meta.label.as_deref(), Some("One"));
            assert_eq!(slot.first_ip.as_deref(), Some("203.0.113.1"));
            assert_eq!(slot.last_seen, 5000);
        }
        assert!(matches!(
            tokens.resolve(&id, "203.0.113.2", 6000),
            Found::WrongNetwork(None)
        ));
    }

    #[test]
    fn what_cannot_be_held_exactly_is_refused_and_named() {
        let tokens = StreamTokens::default();
        let odd = [
            serde_json::json!({"label": ["a", "b"]}),
            serde_json::json!({"kind": "radio"}),
            serde_json::json!({"profileId": "1"}),
            serde_json::json!({"resolve": {"cmd": null}}),
            serde_json::json!({"resolve": {"page": "1"}}),
            serde_json::json!({"later": 1}),
            serde_json::json!({"resource": null}),
        ];
        for more in odd {
            let id = Token::random();
            let gone = Token::random();
            let fine = Token::random();
            let answer = put(
                &tokens,
                &[
                    new_token(id, &more),
                    new_token(fine, &serde_json::json!({"label": null})),
                ],
                &serde_json::json!({ gone.hex(): 5 }),
            );
            assert_eq!(
                answer,
                serde_json::json!({"refused": [id.hex()], "missing": [gone.hex()]})
            );
            assert!(matches!(tokens.resolve(&id, "", 1000), Found::Unknown));
            assert!(matches!(tokens.resolve(&fine, "", 1000), Found::Entry(_)));
        }
        assert!(tokens.put(&serde_json::json!({"tokens": {}})).is_none());
    }

    #[test]
    fn nodes_stable_links_are_reused_here() {
        let tokens = StreamTokens::default();
        let id = Token::random();
        let own = Own {
            part: Some(Part::File),
            brief: true,
            variant: None,
            network: None,
        };
        let more = serde_json::json!({"part": "file", "brief": true, "stable": true});
        put(&tokens, &[new_token(id, &more)], &serde_json::json!({}));
        let meta = Arc::new(Meta::default());
        let again = tokens.mint_or_reuse("http://a.invalid/1", "v", None, &meta, own.clone(), 2000);
        assert!(again == id);
        let late = 2000 + PART_TTL_MS + 1;
        assert!(
            tokens.mint_or_reuse("http://a.invalid/1", "v", None, &meta, own, late) != id,
            "over"
        );
    }

    #[test]
    fn two_networks_taking_turns_keep_one_link_each() {
        let tokens = StreamTokens::default();
        let meta = Arc::new(Meta::default());
        let link = |ip: &str, now: u64| {
            let own = Own {
                network: network_of(ip),
                ..Own::default()
            };
            let token = tokens.mint_or_reuse("ch<_>1", "v", None, &meta, own, now);
            assert!(matches!(tokens.resolve(&token, ip, now), Found::Entry(_)));
            token
        };
        let (home, phone) = (link("192.168.1.2", 1), link("203.0.113.9", 2));
        assert!(home != phone);
        for turn in 3..100 {
            assert!(link("10.0.0.7", turn) == home);
            assert!(link("203.0.113.9", turn) == phone);
        }
        assert_eq!(tokens.counts().tokens, 2);
        assert_eq!(tokens.counts().stable, 2);
    }

    #[test]
    fn equal_details_and_addresses_are_kept_once() {
        let tokens = StreamTokens::default();
        let (a, b) = (Token::random(), Token::random());
        let of = |id: Token, user: &str| {
            let more = serde_json::json!({"userLabel": user, "itemId": "7", "attemptId": id.hex(),
                "resolve": {"cmd": "http://a.invalid/1"}});
            new_token(id, &more)
        };
        put(
            &tokens,
            &[of(a, "one"), of(b, "two")],
            &serde_json::json!({}),
        );
        assert_eq!(tokens.counts().metas, 1);
        let held = tokens.held();
        let (one, two) = (&held.tokens[&a].entry, &held.tokens[&b].entry);
        assert!(Arc::ptr_eq(&one.resource, &two.resource));
        assert_eq!(one.attempt_id(&a), Some(a.hex()));
        assert_eq!(two.attempt_id(&b), Some(b.hex()));
    }

    static GET: Method = Method::GET;
    static POST: Method = Method::POST;

    fn line<'a>(path: &'a str, query: Option<&'a str>) -> RequestLine<'a> {
        RequestLine {
            method: &GET,
            path,
            query,
        }
    }

    #[test]
    fn where_a_request_names_its_token() {
        let id = Token::random();
        let hex = id.hex();
        let twice = format!("t={hex}&t={hex}");
        let once = format!("id=1&t={hex}&play=1");
        let segment = format!("/player/{hex}.ts");
        assert!(line("/live.m3u8", Some(&once)).token() == Some(id));
        assert!(line("/api/proxy", Some(&once)).token() == Some(id));
        assert!(line(&segment, None).token() == Some(id));
        assert!(line("/live.m3u8", Some(&twice)).token().is_none());
        assert!(line("/live.m3u8", None).token().is_none());
        assert!(line("/other", Some(&once)).token().is_none());
        assert!(Token::parse(&hex.to_uppercase()).is_none() || !hex.contains(char::is_alphabetic));
        let post = RequestLine {
            method: &POST,
            path: "/api/proxy",
            query: Some(&once),
        };
        assert!(post.token().is_none());
        let kept = RequestLine {
            path: "/api/v2/subtitles/kept",
            ..post
        };
        assert!(kept.token() == Some(id));
    }

    #[test]
    fn node_gets_the_entry_only_once_it_takes_part_and_when_it_fits() {
        let tokens = StreamTokens::default();
        let front = HeaderValue::from_static("front");
        let id = Token::random();
        let query = format!("t={}", id.hex());
        let ask = line("/api/proxy", Some(&query));
        let header = |taken| tokens.header_for_node(&ask, &front, "203.0.113.1", taken, 1000);
        assert!(header(100).is_none(), "an older Node");
        put(
            &tokens,
            &[new_token(id, &serde_json::json!({"label": "Ça ✓"}))],
            &serde_json::json!({}),
        );
        let value = header(100).unwrap();
        assert!(value.is_sensitive());
        let text = std::str::from_utf8(value.as_bytes()).unwrap();
        let verdict: Value = serde_json::from_str(text.strip_prefix("front.").unwrap()).unwrap();
        assert_eq!(verdict["is"], "found");
        assert_eq!(verdict["entry"]["label"], "Ça ✓");
        assert_eq!(verdict["entry"]["firstIp"], "203.0.113.1");
        assert!(header(HEADERS_MAX).is_none(), "no room: Node asks");
        let long = format!("{query}&pad={}", "x".repeat(HEADERS_MAX - 100));
        let long = line("/api/proxy", Some(&long));
        let header = tokens.header_for_node(&long, &front, "203.0.113.1", 100, 1000);
        assert!(header.is_none(), "the target counts too");
        let asked = serde_json::json!({"token": id.hex(), "ip": "203.0.113.1"});
        assert_eq!(tokens.answer_resolve(&asked, 1000).unwrap(), verdict);
    }
}
