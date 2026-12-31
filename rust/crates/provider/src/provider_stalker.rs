//! The client of a Stalker portal (src/providers/stalker.ts), with what stands around it in Node: the
//! ids of the profile (profileIds.ts), the pace (portalPace.ts), the brake on signing in
//! (signInBrake.ts), the retries of its HTTP client (httpClient.ts) and the live link's tries
//! (cmdPlayer.ts). rust/tests/cases/provider-stalker.json records what Node asks a portal, when, and
//! what it makes of the answers.
//!
//! What must stay true:
//! - **One account is one device.** While this runs with `Power` on, Node asks the portal nothing.
//! - **One sign-in at a time**, whoever needs it: all others wait for it and then use its session. After a
//!   failed one there is a pause for all (provider_brake.rs). An admin's action ends one that is under
//!   way; the next starts only when it has ended. That one begins is on the disk before the handshake goes
//!   out (provider_profile.rs `SignInNote`): a server that dies each time does not sign in each time.
//! - **An hour without use is no reason for a handshake.** The last token is renewed, after a restart too;
//!   only when the portal refuses it is a new session made. While the portal is away nothing is asked with a
//!   token whose hour is over.
//! - **A refused question is not a dead session.** In a new session one question that is refused never
//!   signs in, however often it is asked; two different ones with no answer between do.
//! - **Equal questions at the same moment are one request** (lists and play links), on a task of its own:
//!   a viewer who leaves does not take the answer from the others. But a person never waits for what the
//!   background asks: that may stand in a paused line. Links are never kept; lists are.
//! - **What a session began ends with its profile** (`switch`): nothing more goes to the old portal, and
//!   its session is not kept over the new one's.
//! - No address, command or token goes in the log. An answer holds all three: `Given` has no Debug.
//!
//! Better than Node, on purpose (`rust` in the recording says what is asked instead, or
//! provider_stalker_tests.rs has a test):
//! - a request takes the session's token when it goes out, at every try, and waits for a sign-in that is
//!   under way then. Node takes it before the request queues;
//! - only a list is kept for long, and only an answer counts as one: a maintenance page is asked for again
//!   after a minute, and does not say that the portal is well;
//! - another device's session is not tried (Node sends it once, and is refused), an edit of the profile
//!   that leaves the device as it is keeps the session, and nothing goes to the old portal after a switch;
//! - a person does not wait for what the background asks;
//! - when the breaker opens, who waits for one of the five places is not sent any more; Node gives the
//!   places on before it counts the failures;
//! - a portal may ask for a wait of more than half an hour (an admin's action cuts it down to that), and a
//!   pause survives a restart.
//!
//! Nothing here unpacks `br`. The portal that packs so gets no more offer of it, which is kept with the
//! session. The question that showed it is asked again at once, but for a handshake and a play link: no
//! portal shall see two of those.
//!
//! Not here: the watchdog, which Node never starts.

#![allow(dead_code)] // wired by the lead

use crate::catalog_build_json::{number_of, push_number};
use crate::provider_brake::{Brake, Failure};
use crate::provider_counts::{Counts, category_of};
use crate::provider_door::{self, Op, ProviderDoor};
use crate::provider_downloads::{Device, address_in};
use crate::provider_ids::{portal_id, scoped_answer};
use crate::provider_json::{
    entries, is_list, is_truthy, member, members, place_of, plain_text, quoted,
};
use crate::provider_pace::{Breaker, Clock, Knobs, KnobsNow, Later, Paces, Turns, Way, locked};
use crate::provider_profile::{Kind, Memory, Profile, SignInNote, Stored, Unfinished};
use crate::provider_standing::{End, Standing, day_in};
use crate::provider_wire::{Param, Trouble, Wire, WireAsk, codings, header_text, query};
use crate::upstream::Facts;
use serde_json::Value;
use std::collections::HashMap;
use std::future::Future;
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::{Arc, Mutex, MutexGuard};
use tokio::sync::oneshot;
use tokio::task::AbortHandle;

/// Requests to the portal at once.
const AT_ONCE: usize = 5;
const TOKEN_MS: u64 = 3600 * 1000;
/// A token is renewed when it has no more than this left.
const NEAR_END_MS: u64 = 5 * 60 * 1000;
const LISTS_MS: u64 = 6 * 3600 * 1000;
const PAGES_MS: u64 = 10 * 60 * 1000;
/// Something else in the place of a list: only so long that not every page view asks.
const NO_LIST_MS: u64 = 60 * 1000;
/// What is out of date is thrown away this often.
const SWEEP_MS: u64 = 60 * 1000;
/// A request goes out once more after a new sign-in.
const ATTEMPTS: u32 = 2;
/// In a session younger than this one refused question is refused for itself.
const FRESH_SESSION_MS: u64 = 5 * 60 * 1000;
/// The least time between two sign-ins for a session that another device took; it doubles while signing
/// in does not help (several forbidden channels in a row look the same).
const TAKEN_AGAIN_MS: u64 = 30 * 1000;
const TAKEN_AGAIN_LONGEST_MS: u64 = 30 * 60 * 1000;
/// The clock on the wall is corrected by less than this all the time.
const SLEPT_MS: u64 = 60 * 1000;
/// A handshake's token whose profile call did not get through is used for the next try this long.
const UNFINISHED_MS: u64 = 60 * 60 * 1000;
/// Some portals say no to a dead token with a page. So many answers in a row that are neither yes nor no,
/// when a token whose hour is over is renewed, and it counts as refused.
const UNCLEAR_ANSWERS: u32 = 3;
const LINK_TRIES: u32 = 10;
const LINK_PAUSE_MS: u64 = 1000;
/// After a network failure: this, then twice as long each time.
const RETRY_MS: u64 = 1000;

const LOAD: &str = "/server/load.php";
const ROOT: &str = "/portal.php";
const AGENT: &str = "Mozilla/5.0 (QtEmbedded; U; Linux; C) AppleWebKit/533.3 (KHTML, like Gecko) MAG250 stbapp rv:2.7.3-r7-250 Safari/533.3";
const FIRMWARE: &str = "ImageDescription: 0.2.18-r14-pub-250; ImageDate: Fri Jan 15 15:20:44 EET 2016; PORTAL version: 5.1.0; API Version: JS API version: 328; STB API version: 134; Player Engine version: 0x566";
const HARDWARE: &str = "500482917046b738ac8dea718bc1e8c3";
/// How the text begins that a portal gives, with status 200, when it does not know the session.
const REFUSAL: &str = "\"Authorization failed.";

pub type Params = Vec<(&'static str, Param)>;
pub type Answered = Result<Arc<str>, Trouble>;
type SignedIn = Result<String, Trouble>;

/// An answer under way: who comes to it stands in line, and the line is served in order.
pub struct Told<T>(Arc<Mutex<Line<T>>>);

enum Line<T> {
    Waiting(Vec<oneshot::Sender<T>>),
    Answered(T),
    /// The task ended without an answer.
    Lost,
}

impl<T> Clone for Told<T> {
    fn clone(&self) -> Self {
        Told(self.0.clone())
    }
}

/// Held by the task: when it ends without an answer, nobody waits for ever.
struct Telling<T>(Told<T>);

impl<T: Clone> Telling<T> {
    fn tell(self, answer: T) {
        let told = Line::Answered(answer.clone());
        let line = std::mem::replace(&mut *locked(&self.0.0), told);
        if let Line::Waiting(line) = line {
            for one in line {
                // Who left does not take it.
                let _ = one.send(answer.clone());
            }
        }
    }
}

impl<T> Drop for Telling<T> {
    fn drop(&mut self) {
        let mut line = locked(&self.0.0);
        if matches!(*line, Line::Waiting(_)) {
            *line = Line::Lost;
        }
    }
}

/// Starts `work` on a task of its own; all who hold what this gives get its answer.
pub fn shared<T: Clone + Send + Sync + 'static>(
    work: impl Future<Output = T> + Send + 'static,
) -> Told<T> {
    shared_until(work).0
}

/// The same, and what ends it before.
fn shared_until<T: Clone + Send + Sync + 'static>(
    work: impl Future<Output = T> + Send + 'static,
) -> (Told<T>, AbortHandle) {
    let told = Told(Arc::new(Mutex::new(Line::Waiting(Vec::new()))));
    let telling = Telling(told.clone());
    let task = tokio::spawn(async move { telling.tell(work.await) });
    (told, task.abort_handle())
}

/// None: the task ended without an answer.
pub async fn answer_of<T: Clone>(told: Told<T>) -> Option<T> {
    let mine = match &mut *locked(&told.0) {
        Line::Waiting(line) => {
            let (tell, mine) = oneshot::channel();
            line.push(tell);
            mine
        }
        Line::Answered(answer) => return Some(answer.clone()),
        Line::Lost => return None,
    };
    mine.await.ok()
}

/// What is under way, for whoever comes to it: None when its task has ended.
pub fn under_way<T>(told: Option<&Told<T>>) -> Option<Told<T>> {
    told.filter(|told| matches!(*locked(&told.0), Line::Waiting(_)))
        .cloned()
}

/// What the portal gave, in the form `JSON.stringify` gives it, and the id range its ids are in.
#[derive(Clone)]
pub struct Given {
    pub json: Arc<str>,
    pub slot: u64,
}

pub type Got = Result<Given, Trouble>;

/// The filters of a list of titles, as getMovies and getSeries take them, with this server's ids. What
/// is undefined has getMovies's default.
#[derive(Clone)]
pub struct ListAsk {
    pub category: Param,
    pub page: Param,
    pub movie_id: Param,
    pub season_id: Param,
    pub episode_id: Param,
    pub search: Param,
    pub sort: Param,
}

impl ListAsk {
    /// From the arguments of provider_door.rs.
    pub fn from_args(args: &Value) -> ListAsk {
        let of = |name: &str| param_of(args.get(name));
        // `if (search)`, `sort || "added"`: only a text can be true here.
        let text = |name: &str| param_of(args.get(name).filter(|value| value.is_string()));
        ListAsk {
            category: of("category"),
            page: of("page"),
            movie_id: of("movieId"),
            season_id: of("seasonId"),
            episode_id: of("episodeId"),
            search: text("search"),
            sort: text("sort"),
        }
    }
}

/// A play link asked for; `id` and `series` are this server's.
#[derive(Clone)]
pub struct LinkAsk {
    pub series: Param,
    pub id: Param,
    pub download: Param,
    /// The portal's own command, when it is known.
    pub cmd: Option<String>,
}

impl LinkAsk {
    /// From the arguments of provider_door.rs, as providerDoor.ts linkArgs reads them.
    pub fn from_args(args: &Value) -> LinkAsk {
        let of = |name: &str| param_of(args.get(name));
        LinkAsk {
            series: of("series"),
            id: Param::Text(js_number(&of("id"))),
            download: match of("download") {
                Param::Undefined => "0".into(),
                given => Param::Text(js_number(&given)),
            },
            cmd: args.get("cmd").and_then(Value::as_str).map(String::from),
        }
    }
}

/// A value as axios writes it in an address. A list or an object has no place in one.
pub fn param_of(value: Option<&Value>) -> Param {
    match value {
        None => Param::Undefined,
        Some(Value::Null | Value::Array(_) | Value::Object(_)) => Param::Null,
        Some(Value::String(text)) => text.as_str().into(),
        Some(Value::Number(n)) => match n.as_f64() {
            Some(n) => Param::Text(number_text(n)),
            None => Param::Null,
        },
        Some(Value::Bool(b)) => Param::Text(b.to_string()),
    }
}

/// `String(n)`.
fn number_text(n: f64) -> String {
    let mut out = Vec::new();
    push_number(n, &mut out);
    String::from_utf8(out).unwrap_or_default()
}

/// `String(Number(value))`. A number in another base (0x10) is none here: no portal has such ids.
pub fn js_number(value: &Param) -> String {
    number_text(match value {
        Param::Undefined => f64::NAN,
        Param::Null => 0.0,
        Param::Text(text) => number_of(text).unwrap_or(f64::NAN),
    })
}

/// A default value: for undefined only.
fn or_default(value: Param, other: &str) -> Param {
    match value {
        Param::Undefined => other.into(),
        given => given,
    }
}

/// The text, unless it is none or "".
fn filled(value: Param) -> Option<String> {
    match value {
        Param::Text(text) if !text.is_empty() => Some(text),
        _ => None,
    }
}

/// Whose token a request carries.
#[derive(Clone, Copy)]
enum Auth<'a> {
    /// This one: the calls that sign in, and the one for the subscription's end.
    Token(&'a str),
    /// The session's, as it is when the request goes out; the device's number goes with it.
    Session(&'a Mutex<Sent>),
}

/// The session a request went out in; None: it did not.
type Sent = Option<u64>;

/// Why a refused question is asked once more.
#[derive(Clone, Copy, PartialEq, Eq)]
enum Again {
    /// There is a newer session, or the one of before was old.
    Newer,
    /// The session seems to have been another device's.
    Taken,
}

/// One question for the portal.
struct Question {
    endpoint: &'static str,
    kind: &'static str,
    action: &'static str,
    /// The others, in their order in the address.
    params: Params,
}

impl Question {
    /// How long its answer is kept; None: it is not.
    fn kept_for(&self) -> Option<u64> {
        match self.action {
            "get_genres" | "get_categories" | "get_all_channels" => Some(LISTS_MS),
            "get_ordered_list" | "get_epg" | "get_all_program_for_ch" => Some(PAGES_MS),
            _ => None,
        }
    }

    fn link_kind(&self) -> Option<&'static str> {
        (self.action == "create_link").then_some(match self.kind {
            "itv" => "live",
            "vod" => "movie",
            _ => "other",
        })
    }

    /// Equal for equal questions.
    fn key(&self) -> String {
        let mut params: Vec<_> = self.params.iter().collect();
        params.sort_by_key(|(name, _)| *name);
        let mut key = format!("{}|{}|{}", self.endpoint, self.kind, self.action);
        for (name, value) in params {
            key.push('|');
            key.push_str(name);
            key.push(':');
            key.push_str(value.as_key());
        }
        key
    }
}

/// An answer of the portal's own making; a page or nothing is none.
fn is_answer(json: &str) -> bool {
    member(json, "js").is_some()
}

/// What is kept for long: a list, or an object that holds one.
fn is_kept(json: &str) -> bool {
    member(json, "js").is_some_and(|js| is_list(js) || member(js, "data").is_some())
}

#[derive(Clone)]
struct Token {
    text: String,
    /// Not used after this, but to be renewed.
    until: u64,
}

struct Kept {
    json: Arc<str>,
    until: u64,
}

struct State {
    token: Option<Token>,
    /// The last token the portal took and has not refused since. An admin's new token leaves it: when the
    /// handshake brings none, it goes on.
    known: Option<String>,
    /// Answers in a row to its renewal that were neither yes nor no.
    unclear_answers: u32,
    /// The next sign-in is a handshake in any case.
    wants_new: bool,
    /// What the handshake gave besides the token: a value the profile call sends back.
    random: Param,
    /// The device's number at the portal, from its profile.
    uid: String,
    /// When the subscription ends, by the last profile that said something of it (`Standing::ends`).
    ends: Option<Option<End>>,
    /// Counts the sign-ins, to tell a refused session from a newer one: portals give the same token twice.
    session: u64,
    /// When the portal last said that the session is good; None: not known (one from before a restart).
    proven_at: Option<u64>,
    /// The question a new session was refused, until the portal answers one.
    refused_question: Option<String>,
    taken_again_ms: u64,

    /// Raised by an admin's action: a sign-in begun before it changes nothing any more.
    generation: u64,
    sign_in: Option<Told<SignedIn>>,
    /// Ends that sign-in's requests.
    abort: Option<AbortHandle>,
    /// One that was ended, until it has: the next one waits for it.
    superseded: Option<Told<SignedIn>>,
    is_taken_sign_in: bool,
    /// The session a refusal ended, until the new one is there: it goes on when the portal is away.
    replaced: Option<Token>,
    /// `replaced` is one the start put behind a begun sign-in, not one the portal refused; its `random`.
    set_aside: Option<Param>,
    /// A handshake's token that still needs its profile call, and until when it may be used.
    unfinished: Option<(String, u64)>,
    brake: Brake,
    /// Something of the two is kept for after a restart.
    is_noted: bool,
    /// The portal packs its answers as `br` when that is offered.
    packs_as_br: bool,

    in_flight: HashMap<String, Told<Answered>>,
    live_links: HashMap<String, Told<Option<String>>>,
    kept: HashMap<String, Kept>,
    swept_at: u64,
    breaker: Breaker,
    last_asked_at: u64,
}

impl State {
    fn new() -> State {
        State {
            token: None,
            known: None,
            unclear_answers: 0,
            wants_new: false,
            random: "".into(),
            uid: String::new(),
            ends: None,
            session: 0,
            proven_at: None,
            refused_question: None,
            taken_again_ms: TAKEN_AGAIN_MS,
            generation: 0,
            sign_in: None,
            abort: None,
            superseded: None,
            is_taken_sign_in: false,
            replaced: None,
            set_aside: None,
            unfinished: None,
            brake: Brake::default(),
            is_noted: false,
            packs_as_br: false,
            in_flight: HashMap::new(),
            live_links: HashMap::new(),
            kept: HashMap::new(),
            swept_at: 0,
            breaker: Breaker::default(),
            last_asked_at: 0,
        }
    }

    fn set_token(&mut self, text: String, now: u64) {
        let until = now + TOKEN_MS;
        self.token = Some(Token { text, until });
    }

    fn token_text(&self) -> Option<String> {
        self.token.as_ref().map(|token| token.text.clone())
    }

    /// The token, unless its hour is over.
    fn good_token(&self, now: u64) -> Option<String> {
        let good = self.token.as_ref().filter(|token| token.until >= now);
        good.map(|token| token.text.clone())
    }

    /// The session as it is kept over a restart.
    fn stored(&self, now: u64, wall: u64) -> Option<Stored> {
        let token = self.token.as_ref()?;
        Some(Stored {
            token: token.text.clone(),
            at: (wall + token.until).saturating_sub(now + TOKEN_MS),
            uid: self.uid.clone(),
            random: self.random.clone(),
            packs_as_br: self.packs_as_br,
        })
    }

    /// There is no token, or it ends soon.
    fn needs_session(&self, now: u64) -> bool {
        let good = self.token.as_ref();
        good.is_none_or(|token| token.until <= now + NEAR_END_MS)
    }

    fn kept_at(&self, key: &str, now: u64) -> Option<Arc<str>> {
        let kept = self.kept.get(key).filter(|kept| kept.until >= now);
        kept.map(|kept| kept.json.clone())
    }

    fn keep(&mut self, key: &str, json: Arc<str>, now: u64, for_ms: u64) {
        if now.saturating_sub(self.swept_at) >= SWEEP_MS {
            self.swept_at = now;
            self.kept.retain(|_, kept| kept.until >= now);
        }
        let until = now + for_ms;
        self.kept.insert(key.to_string(), Kept { json, until });
    }

    /// The portal does not take `token`: a sign-in that was begun with another one stays.
    fn give_up(&mut self, token: &str) {
        let begun = self.unfinished.take();
        self.unfinished = begun.filter(|(begun, _)| begun != token);
    }

    /// An admin's action: whatever failed before, the next request may sign in, and a sign-in under way
    /// does so for nobody any more.
    fn start_over(&mut self) {
        self.generation += 1;
        self.wants_new = false;
        if let Some(told) = under_way(self.sign_in.as_ref()) {
            self.superseded = Some(told);
        }
        self.sign_in = None;
        if let Some(abort) = self.abort.take() {
            abort.abort();
        }
        self.is_taken_sign_in = false;
        self.replaced = None;
        self.set_aside = None;
        self.unfinished = None;
        self.brake.reset();
        self.breaker.reset();
        self.proven_at = None;
        self.refused_question = None;
        self.taken_again_ms = TAKEN_AGAIN_MS;
    }
}

/// For how long the machine has slept. The clock that never jumps stands still meanwhile on most systems, and a
/// portal's hour does not.
struct Slept {
    /// How far the clock on the wall was ahead of the other one.
    ahead: u64,
    total: u64,
}

impl Slept {
    fn new(now: u64, wall: u64) -> Slept {
        Slept {
            ahead: wall.saturating_sub(now),
            total: 0,
        }
    }

    /// A clock that is set forward looks the same; one that is set back changes nothing.
    fn until(&mut self, now: u64, wall: u64) -> u64 {
        let ahead = wall.saturating_sub(now);
        let more = ahead.saturating_sub(self.ahead);
        if more >= SLEPT_MS {
            self.total += more;
        }
        if more >= SLEPT_MS || ahead < self.ahead {
            self.ahead = ahead;
        }
        self.total
    }
}

/// What outlives a profile.
struct Parts {
    wire: Arc<dyn Wire>,
    clock: Arc<dyn Clock>,
    memory: Arc<dyn Memory>,
    knobs: KnobsNow,
    paces: Paces,
    turns: Turns,
    counts: Counts,
}

/// The client: the session of the active profile, or none.
pub struct Stalker {
    parts: Arc<Parts>,
    session: Mutex<Option<Arc<Session>>>,
}

impl Stalker {
    /// Without a profile it answers nothing: see `switch`.
    pub fn new(
        wire: Arc<dyn Wire>,
        clock: Arc<dyn Clock>,
        memory: Arc<dyn Memory>,
        knobs: KnobsNow,
    ) -> Self {
        Stalker {
            parts: Arc::new(Parts {
                paces: Paces::new(clock.clone(), knobs.clone(), memory.clone()),
                turns: Turns::new(AT_ONCE),
                counts: Counts::default(),
                wire,
                clock,
                memory,
                knobs,
            }),
            session: Mutex::new(None),
        }
    }

    /// Takes the active profile after an admin's action (a switch, an edit). The same device goes on with
    /// its session, and its lists and whatever failed before are forgotten; another one starts with what
    /// is kept of its own. None (also when `Profile::active` is an error), or a profile of another kind:
    /// there is no portal, and nothing is asked. Reads the database: not for a thread that serves requests.
    /// Gives why it could not be taken: what is kept can't be read now. Then the client is the one of before.
    pub fn switch(&self, profile: Option<Profile>) -> Option<String> {
        self.take(profile, true).err()
    }

    /// The same when the server starts: said again, it changes nothing, so no brake is lifted by it.
    pub fn start(&self, profile: Option<Profile>) -> Option<String> {
        self.take(profile, false).err()
    }

    /// From now on nothing new is asked, until `switch`: the profile is about to change.
    pub fn hold(&self) {
        if let Some(session) = self.session() {
            session.is_held.store(true, Ordering::Release);
        }
    }

    /// The end: nothing new is asked. A sign-in under way may end within `limit_ms`, for its handshake
    /// has gone out; what is cut then goes on after the restart.
    pub async fn stop(&self, limit_ms: u64) {
        let Some(session) = self.session() else {
            return;
        };
        session.is_held.store(true, Ordering::Release);
        let signing_in = under_way(session.state().sign_in.as_ref());
        if let Some(told) = signing_in {
            tokio::select! {
                _ = answer_of(told) => {}
                () = self.parts.clock.sleep(limit_ms) => {}
            }
        }
        session.closed.store(true, Ordering::Release);
        let abort = session.state().abort.take();
        if let Some(abort) = abort {
            abort.abort();
        }
    }

    fn take(&self, profile: Option<Profile>, by_hand: bool) -> Result<(), String> {
        let mut current = locked(&self.session);
        let profile = profile.filter(|profile| profile.kind == Kind::Stalker);
        if let (Some(session), Some(profile)) = (&*current, &profile)
            && session.device == profile.device()
        {
            session.slot.store(profile.slot, Ordering::Release);
            if by_hand {
                session.forget();
            }
            session.is_held.store(false, Ordering::Release);
            return Ok(());
        }
        let next = profile.map(|profile| Session::start(&self.parts, profile));
        let next = next.transpose()?;
        if let Some(old) = current.take() {
            old.closed.store(true, Ordering::Release);
            old.start_over(&mut old.state());
        }
        *current = next;
        Ok(())
    }

    /// The session questions go to; None: the active profile is no Stalker portal. Hold it for one need
    /// only: after a switch it answers `Trouble::Switched`.
    pub fn session(&self) -> Option<Arc<Session>> {
        locked(&self.session).clone()
    }

    pub fn counts(&self) -> &Counts {
        &self.parts.counts
    }

    /// For Admin's overview (portalPaceState): the pause between background requests, for how long they
    /// are paused, and the strikes, per portal.
    pub fn pace(&self) -> Vec<(u64, u64, u32)> {
        self.parts.paces.state()
    }

    /// For how long nobody signs in now, and why (`Brake::left`).
    pub fn sign_in_waits(&self) -> Option<(u64, &'static str)> {
        let session = self.session()?;
        let now = session.now();
        session.state().brake.left(now)
    }

    /// What it said of the account, without asking.
    pub fn standing(&self) -> Standing {
        self.session().map_or_else(Standing::default, |session| {
            let state = session.state();
            Standing {
                ends: state.ends,
                refused: state.brake.refused(),
            }
        })
    }

    /// Whether it is known to be away or to want quiet: a failed sign-in is waited out, requests are paused, or
    /// too many failed in a row.
    pub fn is_away(&self) -> bool {
        let Some(session) = self.session() else {
            return true;
        };
        let (now, knobs) = (session.now(), (self.parts.knobs)());
        let is_stopped = {
            let mut state = session.state();
            state.brake.left(now).is_some() || state.breaker.is_open(now, &knobs)
        };
        is_stopped || self.pace().iter().any(|(_, paused, _)| *paused > 0)
    }
}

impl ProviderDoor for Stalker {
    /// TMDB's questions are not for a portal: whoever wires this asks elsewhere.
    async fn ask_provider(&self, op: Op, args: Value) -> provider_door::Answer {
        use provider_door::Answer;
        let Some(session) = self.session() else {
            return Answer::Failed(None);
        };
        let got = match op {
            Op::Movies => session.movies(ListAsk::from_args(&args), Way::Person).await,
            Op::Series => session.series(ListAsk::from_args(&args), Way::Person).await,
            Op::MovieLink => session.movie_link(LinkAsk::from_args(&args)).await,
            Op::SeriesLink => session.series_link(LinkAsk::from_args(&args)).await,
            Op::Expiry => Ok(session.expiry().await),
            Op::TmdbSeason | Op::TmdbSeasonCount => return Answer::Failed(None),
        };
        door_answer(got)
    }
}

/// As providerDoor.ts answers.
pub fn door_answer(got: Got) -> provider_door::Answer {
    {
        use provider_door::Answer;
        match got {
            Ok(given) => Answer::Ok(provider_door::Given {
                json: given.json.to_string(),
                slot: i64::try_from(given.slot).ok(),
            }),
            Err(trouble) if trouble.is_down() => Answer::Down,
            Err(trouble) => Answer::Failed(trouble.status()),
        }
    }
}

/// A profile's session with its portal.
pub struct Session {
    parts: Arc<Parts>,
    profile: Profile,
    device: String,
    /// The profile's id range: two profiles may be one device.
    slot: AtomicU64,
    base: String,
    facts: Arc<Facts>,
    closed: AtomicBool,
    /// Nothing new is asked: `Stalker::hold`.
    is_held: AtomicBool,
    slept: Mutex<Slept>,
    state: Mutex<State>,
}

impl Session {
    fn start(parts: &Arc<Parts>, profile: Profile) -> Result<Arc<Session>, String> {
        let device = profile.device();
        let mut state = State::new();
        let (now, wall) = (parts.clock.now(), parts.clock.wall());
        let note = parts.memory.sign_in(&device)?.unwrap_or_default();
        state.is_noted = note != SignInNote::default();
        state.brake = Brake::from_kept(note.brake, now, wall);
        if let Some(kept) = parts.memory.session(&device)? {
            // Within its hour it is used at once; older, it is renewed before anything is asked.
            let age = wall.saturating_sub(kept.at);
            let until = match TOKEN_MS.checked_sub(age) {
                Some(left) if left > 0 => now + left,
                _ => now.saturating_sub(1),
            };
            state.known = Some(kept.token.clone());
            state.token = Some(Token {
                text: kept.token,
                until,
            });
            state.uid = kept.uid;
            state.random = kept.random;
            state.packs_as_br = kept.packs_as_br;
        }
        if let Some(begun) = note.unfinished.filter(|begun| begun.until > wall) {
            let left = (begun.until - wall).min(UNFINISHED_MS);
            if state.known.as_ref() != Some(&begun.token) && state.good_token(now).is_none() {
                // It came in the place of that session, whose hour is over.
                state.known = None;
                state.replaced = state.token.take();
                state.set_aside = state.replaced.as_ref().map(|_| state.random.clone());
            }
            state.unfinished = Some((begun.token, now + left));
            state.random = begun.random;
        }
        Ok(Arc::new(Session {
            parts: parts.clone(),
            base: profile.base_url(),
            facts: Arc::new(profile.facts()),
            slot: AtomicU64::new(profile.slot),
            device,
            profile,
            closed: AtomicBool::new(false),
            is_held: AtomicBool::new(false),
            slept: Mutex::new(Slept::new(now, wall)),
            state: Mutex::new(state),
        }))
    }

    fn state(&self) -> MutexGuard<'_, State> {
        locked(&self.state)
    }

    pub fn slot(&self) -> u64 {
        self.slot.load(Ordering::Acquire)
    }

    /// The clock's: for every pause, which no change of the clock on the wall may end early.
    fn now(&self) -> u64 {
        self.parts.clock.now()
    }

    /// The same and what the machine slept: for how old the tokens and the kept answers are.
    fn aged(&self) -> u64 {
        let (now, wall) = (self.parts.clock.now(), self.parts.clock.wall());
        now + locked(&self.slept).until(now, wall)
    }

    fn knobs(&self) -> Knobs {
        (self.parts.knobs)()
    }

    fn check_open(&self) -> Result<(), Trouble> {
        if self.closed.load(Ordering::Acquire) {
            return Err(Trouble::Switched);
        }
        Ok(())
    }

    /// The same for whatever begins now.
    fn check_free(&self) -> Result<(), Trouble> {
        if self.is_held.load(Ordering::Acquire) {
            return Err(Trouble::Switched);
        }
        self.check_open()
    }

    /// Notes for after a restart how far signing in has come, and that `brake` holds.
    fn note_sign_in(&self, state: &mut State, brake: &Brake) -> Later<bool> {
        let (now, wall) = (self.aged(), self.parts.clock.wall());
        let unfinished = state.unfinished.as_ref().filter(|(_, until)| *until > now);
        let note = SignInNote {
            brake: brake.kept(self.now(), wall),
            unfinished: unfinished.map(|(token, until)| Unfinished {
                token: token.clone(),
                random: state.random.clone(),
                until: wall + (until - now),
            }),
        };
        state.is_noted = note != SignInNote::default();
        self.parts.memory.keep_sign_in(&self.device, &note)
    }

    /// The same for what there is now, when it has changed anything.
    fn note_what_is(&self, state: &mut State) {
        if state.is_noted || state.unfinished.is_some() {
            let brake = state.brake.clone();
            drop(self.note_sign_in(state, &brake));
        }
    }

    /// An admin's action: nothing that failed before counts.
    fn start_over(&self, state: &mut State) {
        state.start_over();
        self.note_what_is(state);
    }

    /// stalker.ts getPhpUrl.
    fn endpoint(&self) -> &'static str {
        if self.profile.context_path.is_empty() {
            ROOT
        } else {
            LOAD
        }
    }

    // ---- requests -------------------------------------------------------------------------------

    /// In the order and spelling of Node's, which a portal may know the device by.
    fn headers(&self, token: &str) -> Vec<(&'static str, String)> {
        let device = &self.profile;
        let model = match device.stb_type.as_str() {
            "" => "MAG250",
            model => model,
        };
        let mac = &device.mac;
        let mut headers = vec![
            ("Accept", "*/*".to_string()),
            ("Content-Type", "application/json".to_string()),
            ("User-Agent", AGENT.to_string()),
            (
                "X-User-Agent",
                format!("model={model};link=wifi;mac={mac};pkg=2.24.0-r19-250"),
            ),
            (
                "Cookie",
                format!("mac={mac}; stb_lang=en; timezone=Europe/London"),
            ),
            ("Authorization", format!("Bearer {token}")),
        ];
        if let Some(serial) = &device.serial_number {
            headers.push(("SN", serial.clone()));
        }
        headers.extend([
            (
                "Accept-Encoding",
                codings(!self.state().packs_as_br).to_string(),
            ),
            ("Connection", "keep-alive".to_string()),
            // Stalker's own spelling.
            ("Referrer", self.base.clone()),
            ("Host", String::new()),
        ]);
        for (_, value) in &mut headers {
            *value = header_text(value);
        }
        headers
    }

    /// stalker.ts httpRequest with httpClient.ts's retries after a network failure. A 429 is the pace's
    /// to wait out. `background`: so is a failure.
    async fn send(
        self: &Arc<Self>,
        kind: &str,
        endpoint: &str,
        params: &Params,
        auth: Auth<'_>,
        background: bool,
    ) -> Answered {
        let name = format!("portal {kind}");
        let base = format!("{}{endpoint}?{}", self.base, query(params));
        let timeout_ms = self.knobs().provider_timeout_ms;
        let mut retries = 0;
        loop {
            self.check_open()?;
            let (url, headers) = match auth {
                Auth::Token(token) => (base.clone(), self.headers(token)),
                Auth::Session(sent) => {
                    *locked(sent) = None;
                    self.check_free()?;
                    let (token, session) = self.newest_token().await?;
                    // It may have waited for that.
                    self.check_open()?;
                    *locked(sent) = Some(session);
                    let uid = self.state().uid.clone();
                    let more = [("uid", uid.into()), ("JsHttpRequest", "1-xml".into())];
                    (format!("{base}&{}", query(&more)), self.headers(&token))
                }
            };
            let ask = WireAsk {
                url,
                headers,
                timeout_ms,
                facts: self.facts.clone(),
            };
            self.parts.counts.asked(&name);
            let got = self.parts.wire.send(ask).await;
            let answered = match &got {
                Ok(_) => true,
                Err(broken) => broken.status.is_some(),
            };
            self.parts.counts.contact(answered, self.parts.clock.wall());
            let broken = match got {
                Ok(reply) if reply.status == 200 => return Ok(reply.data),
                Ok(reply) if reply.status == 429 => {
                    let retry_after = reply.retry_after;
                    return Err(Trouble::RateLimited { retry_after });
                }
                Ok(reply) => return Err(Trouble::Status(reply.status)),
                Err(broken) => broken,
            };
            if broken.came_as_br() && self.offers_no_br() {
                let is_once = kind == "stb/handshake" || kind.ends_with("/create_link");
                if !is_once {
                    continue;
                }
            }
            // Node's client looks at the setting from the second one on: with 0 there is one retry.
            let is_last = background || (retries > 0 && retries >= self.knobs().api_retries);
            if is_last || !broken.is_retried {
                return Err(Trouble::Broken(broken));
            }
            self.parts.clock.sleep(RETRY_MS << retries.min(10)).await;
            retries += 1;
            self.check_open()?;
            if matches!(auth, Auth::Session(_)) && self.is_without_session() {
                // Its hour ended meanwhile: a portal that is not there is not asked for a new one now.
                return Err(Trouble::Broken(broken));
            }
        }
    }

    /// There is no token to ask with, and nobody is signing in.
    fn is_without_session(&self) -> bool {
        let now = self.aged();
        let state = self.state();
        state.good_token(now).is_none() && under_way(state.sign_in.as_ref()).is_none()
    }

    /// `br` is not offered from the next request on. Whether it was offered until now.
    fn offers_no_br(&self) -> bool {
        let mut state = self.state();
        let was_offered = !std::mem::replace(&mut state.packs_as_br, true);
        let kept = state.stored(self.aged(), self.parts.clock.wall());
        let kept = kept.filter(|_| was_offered);
        drop(state);
        if let Some(kept) = kept
            && !self.closed.load(Ordering::Acquire)
        {
            self.parts.memory.keep_session(&self.device, &kept);
        }
        was_offered
    }

    // ---- the session ----------------------------------------------------------------------------

    /// getToken: the session's token, signed in for when there is none or it ends soon. `refresh`: a
    /// renewed one in any case.
    pub async fn token(self: &Arc<Self>, refresh: bool) -> SignedIn {
        let mut refresh = refresh;
        loop {
            self.check_free()?;
            let now = self.aged();
            let (told, generation) = {
                let mut state = self.state();
                if !refresh
                    && !state.needs_session(now)
                    && let Some(token) = state.token_text()
                {
                    return Ok(token);
                }
                match self.sign_in(&mut state) {
                    Ok(told) => (told, state.generation),
                    Err(ready) => return ready,
                }
            };
            let answer = answer_of(told).await;
            let is_wanted = self.state().generation == generation;
            match answer {
                Some(answer) if is_wanted || answer.is_ok() => return answer,
                None if is_wanted => return Err(Trouble::SignIn("signing in was given up")),
                _ => {}
            }
            // An admin's action ended it: the corrected session is what is needed.
            refresh = false;
        }
    }

    /// fetchNewToken (GET /api/v2/get-token): a handshake now.
    pub async fn new_token(self: &Arc<Self>) -> SignedIn {
        {
            let mut state = self.state();
            self.start_over(&mut state);
            state.token = None;
            state.wants_new = true;
        }
        self.parts.paces.lift(&self.base);
        self.token(true).await
    }

    /// The sign-in under way, or a new one. Err: none may start now, and this is what there is.
    fn sign_in(self: &Arc<Self>, state: &mut State) -> Result<Told<SignedIn>, SignedIn> {
        if let Some(told) = under_way(state.sign_in.as_ref()) {
            return Ok(told);
        }
        if let Err(paused) = state.brake.check(self.now()) {
            // One that ends soon still holds.
            return Err(state.good_token(self.aged()).ok_or(paused));
        }
        let current = match std::mem::take(&mut state.wants_new) {
            true => None,
            false => state.token_text().or_else(|| state.known.clone()),
        };
        let (me, generation) = (self.clone(), state.generation);
        let before = state.superseded.take();
        let (told, abort) = shared_until(async move {
            if let Some(before) = before {
                // Never two at the portal.
                answer_of(before).await;
            }
            let mut watch = Watch {
                session: me.clone(),
                generation,
                has_ended: false,
            };
            let answer = me.make_session(generation, current).await;
            watch.has_ended = true;
            answer
        });
        state.sign_in = Some(told.clone());
        state.abort = Some(abort);
        Ok(told)
    }

    /// The state, for a sign-in that is still wanted.
    fn wanted(&self, generation: u64) -> Result<MutexGuard<'_, State>, Trouble> {
        let state = self.state();
        if state.generation == generation && !self.closed.load(Ordering::Acquire) {
            return Ok(state);
        }
        Err(Trouble::Switched)
    }

    /// Renews the session with `current`, else makes a new one.
    async fn make_session(self: &Arc<Self>, generation: u64, current: Option<String>) -> SignedIn {
        let good = || self.state().good_token(self.aged());
        if let Err(quiet) = self.parts.paces.leave_alone(&self.base).await {
            if current.is_none() {
                self.sign_in_failed(generation, &quiet)?;
            }
            return good().ok_or(quiet);
        }
        if let Some(token) = current {
            let was_good = good().is_some();
            match self.renew(generation, &token).await {
                Ok(()) => return self.renewed(generation, token),
                Err(Trouble::Switched) => return Err(Trouble::Switched),
                Err(trouble) if trouble.failure() == Failure::Away => {
                    // The session may be as good as before: it is renewed later, without a new one.
                    let until = self.aged() + UNFINISHED_MS;
                    {
                        let mut state = self.wanted(generation)?;
                        if was_good {
                            // A newer one that was begun stays, as long as it may be used.
                            let now = until - UNFINISHED_MS;
                            let begun = state.unfinished.take();
                            let begun = begun.filter(|(_, until)| *until > now);
                            state.unfinished = begun.or_else(|| Some((token.clone(), until)));
                        } else if trouble.was_answered() {
                            state.unclear_answers += 1;
                            if state.unclear_answers >= UNCLEAR_ANSWERS {
                                // The next try is one that was begun, or a handshake.
                                state.token = None;
                                state.known = None;
                                state.give_up(&token);
                            }
                        }
                    }
                    self.sign_in_failed(generation, &trouble)?;
                    // But only within its hour: after it nothing is asked until the portal has said yes.
                    return good().ok_or(Trouble::Away);
                }
                Err(trouble) => {
                    log_trouble("provider_session_not_renewed", &trouble);
                    let mut state = self.wanted(generation)?;
                    state.token = None;
                    state.known = None;
                    state.give_up(&token);
                }
            }
        }
        match self.new_session(generation).await {
            Ok(token) => self.signed_in(generation, token),
            Err(Trouble::Switched) => Err(Trouble::Switched),
            Err(NO_TOKEN) => {
                // The session there was, rather than none for everybody.
                let before = self.renew_before(generation).await?;
                self.no_sign_in_for_now(generation, &NO_TOKEN, before.is_none())?;
                before.ok_or(NO_TOKEN)
            }
            Err(trouble) => {
                self.sign_in_failed(generation, &trouble)?;
                // The apps say "not answering" for a portal that is away.
                let is_away = trouble.failure() == Failure::Away && trouble != Trouble::Quiet;
                Err(if is_away { Trouble::Away } else { trouble })
            }
        }
    }

    /// The session of before a handshake that brought no token, when the portal still takes it. It may be
    /// good: the portal never refused it, or only a question in it (a channel the account may not watch).
    async fn renew_before(self: &Arc<Self>, generation: u64) -> Result<Option<String>, Trouble> {
        let before = {
            let state = self.wanted(generation)?;
            let replaced = state.replaced.as_ref().map(|token| token.text.clone());
            state.known.clone().or(replaced)
        };
        let Some(token) = before else {
            return Ok(None);
        };
        match self.renew(generation, &token).await {
            Ok(()) => self.renewed(generation, token).map(Some),
            Err(Trouble::Switched) => Err(Trouble::Switched),
            Err(trouble) => {
                // Without an answer it is asked for again next time, before a handshake.
                let is_open = trouble.failure() == Failure::Away;
                self.wanted(generation)?.known = is_open.then_some(token);
                Ok(None)
            }
        }
    }

    async fn new_session(self: &Arc<Self>, generation: u64) -> SignedIn {
        let now = self.aged();
        let unfinished = self.wanted(generation)?.unfinished.clone();
        if let Some((token, _)) = unfinished.filter(|(_, until)| *until > now) {
            match self.renew(generation, &token).await {
                Ok(()) => {
                    log_renewal();
                    return Ok(token);
                }
                // The portal has forgotten it meanwhile: that is no refusal of the account.
                Err(trouble) if trouble.failure() == Failure::Refused => {
                    self.wanted(generation)?.give_up(&token);
                }
                Err(trouble) => return Err(trouble),
            }
        }
        if let Some(older) = self.renew_set_aside(generation).await? {
            return Ok(older);
        }
        let token = self.shake_hands(generation).await?;
        self.renew(generation, &token).await?;
        Ok(token)
    }

    /// The session the start put behind the begun one: renewed before there is a handshake. None: there is none, or the
    /// portal refuses it too.
    async fn renew_set_aside(self: &Arc<Self>, generation: u64) -> Result<Option<String>, Trouble> {
        let older = {
            let mut state = self.wanted(generation)?;
            let Some(random) = state.set_aside.take() else {
                return Ok(None);
            };
            state.random = random;
            state.replaced.as_ref().map(|token| token.text.clone())
        };
        let Some(older) = older else {
            return Ok(None);
        };
        match self.renew(generation, &older).await {
            Ok(()) => {
                log_renewal();
                Ok(Some(older))
            }
            Err(trouble) if trouble.failure() == Failure::Refused => {
                self.wanted(generation)?.replaced = None;
                Ok(None)
            }
            Err(trouble) => Err(trouble),
        }
    }

    /// `signed_in` with a session there was already.
    fn renewed(&self, generation: u64, token: String) -> SignedIn {
        let token = self.signed_in(generation, token)?;
        log_renewal();
        Ok(token)
    }

    fn signed_in(&self, generation: u64, token: String) -> SignedIn {
        let now = self.aged();
        let kept = {
            let mut state = self.wanted(generation)?;
            state.set_token(token.clone(), now);
            state.known = Some(token.clone());
            state.unclear_answers = 0;
            state.session += 1;
            state.proven_at = Some(self.now());
            state.refused_question = None;
            state.unfinished = None;
            state.replaced = None;
            state.set_aside = None;
            if !state.is_taken_sign_in {
                // What refused before has nothing to do with this session.
                state.taken_again_ms = TAKEN_AGAIN_MS;
            }
            state.is_taken_sign_in = false;
            state.brake.reset();
            self.note_what_is(&mut state);
            state.stored(now, self.parts.clock.wall())
        };
        if let Some(kept) = kept {
            self.parts.memory.keep_session(&self.device, &kept);
        }
        Ok(token)
    }

    /// No new sign-in for a while, and a failure for the breaker unless the portal wants fewer requests.
    fn sign_in_failed(&self, generation: u64, trouble: &Trouble) -> Result<(), Trouble> {
        self.no_sign_in_for_now(generation, trouble, true)
    }

    /// `is_without`: there is no session now. With one the portal is well, and the breaker hears nothing of it.
    fn no_sign_in_for_now(
        &self,
        generation: u64,
        trouble: &Trouble,
        is_without: bool,
    ) -> Result<(), Trouble> {
        let failure = trouble.failure();
        let is_limit = self.parts.paces.note_limit(&self.base, trouble);
        let at_least = match is_limit {
            true => self.parts.paces.asked_for(&self.base),
            false => 0,
        };
        let (now, knobs) = (self.now(), self.knobs());
        let mut state = self.wanted(generation)?;
        if failure != Failure::Away {
            state.unfinished = None;
        }
        let replaced = state.replaced.take();
        state.set_aside = None;
        if failure == Failure::Away && state.token.is_none() {
            state.token = replaced;
        }
        state.is_taken_sign_in = false;
        if *trouble == Trouble::Quiet {
            // It was not asked.
            return Ok(());
        }
        let wait = state.brake.failed(failure, at_least, now);
        let brake = state.brake.clone();
        drop(self.note_sign_in(&mut state, &brake));
        if is_without && !is_limit {
            state.breaker.failure(now, &knobs);
        }
        drop(state);
        crate::log(serde_json::json!({
            "event": "provider_sign_in_failed", "why": format!("{trouble:?}"), "next_try_in_ms": wait,
        }));
        Ok(())
    }

    async fn shake_hands(self: &Arc<Self>, generation: u64) -> SignedIn {
        let device = &self.profile;
        let params: Params = vec![
            ("type", "stb".into()),
            ("action", "handshake".into()),
            ("mac", device.mac.as_str().into()),
            ("device_id", Param::from(&device.device_id1)),
            ("device_id2", Param::from(&device.device_id2)),
            ("serial_number", Param::from(&device.serial_number)),
            ("stb_type", device.stb_type.as_str().into()),
            ("JsHttpRequest", "1-xml".into()),
        ];
        // As one that was refused: that is what holds if this process ends before the answer.
        let noted = {
            let mut state = self.wanted(generation)?;
            state.unfinished = None;
            let mut brake = state.brake.clone();
            brake.failed(Failure::Refused, 0, self.now());
            self.note_sign_in(&mut state, &brake)
        };
        if !noted.await {
            log_trouble("provider_sign_in_not_noted", &Trouble::Away);
            return Err(Trouble::Away);
        }
        let (kind, endpoint) = ("stb/handshake", self.endpoint());
        let answer = self.send(kind, endpoint, &params, Auth::Token(""), false);
        let answer = answered(answer.await?)?;
        let js = member(&answer, "js").unwrap_or("null");
        let token = member(js, "token")
            .filter(|token| is_truthy(token))
            .and_then(plain_text);
        let Some(token) = token else {
            crate::log(serde_json::json!({
                "event": "provider_handshake_without_token", "answer": fields_of(&answer), "js": fields_of(js),
            }));
            return Err(NO_TOKEN);
        };
        let random = match member(js, "random") {
            None => Param::Undefined,
            Some("null") => Param::Null,
            Some(random) => plain_text(random).map_or(Param::Null, Param::Text),
        };
        let until = self.aged() + UNFINISHED_MS;
        let mut state = self.wanted(generation)?;
        state.random = random;
        state.unfinished = Some((token.clone(), until));
        self.note_what_is(&mut state);
        Ok(token)
    }

    /// __refreshToken: the device's profile, which makes the token good for another hour; asked for
    /// again when the portal wants the second step.
    async fn renew(self: &Arc<Self>, generation: u64, token: &str) -> Result<(), Trouble> {
        for step in ["0", "1"] {
            let params = self.profile_params(token, step);
            let (kind, endpoint) = ("stb/get_profile", self.endpoint());
            let answer = self.send(kind, endpoint, &params, Auth::Token(token), false);
            let answer = answered(answer.await?)?;
            let js = member(&answer, "js").filter(|js| is_truthy(js));
            let js = js.ok_or(Trouble::SignIn("no profile in the portal's answer"))?;
            let of = |name: &str| member(js, name).filter(|value| is_truthy(value));
            let uid = of("id").or_else(|| of("uid")).and_then(plain_text);
            {
                let mut state = self.wanted(generation)?;
                if let Some(uid) = uid {
                    state.uid = uid;
                }
                if let Some(ends) = member(js, "expire_billing_date") {
                    state.ends = Some(day_in(ends));
                }
            }
            if matches!(member(js, "blocked"), Some("1" | "\"1\"")) {
                return Err(Trouble::Blocked);
            }
            if member(js, "status") != Some("2") {
                break;
            }
        }
        Ok(())
    }

    fn profile_params(&self, token: &str, step: &str) -> Params {
        let device = &self.profile;
        let (uid, random) = {
            let state = self.state();
            (state.uid.clone(), state.random.clone())
        };
        let seconds = self.parts.clock.wall() / 1000;
        vec![
            ("type", "stb".into()),
            ("action", "get_profile".into()),
            ("hd", "1".into()),
            ("auth_second_step", step.into()),
            ("num_banks", "2".into()),
            ("timestamp", seconds.to_string().into()),
            ("image_version", "218".into()),
            ("video_out", "hdmi".into()),
            ("stb_type", device.stb_type.as_str().into()),
            ("ver", FIRMWARE.into()),
            ("hw_version_2", HARDWARE.into()),
            ("hw_version", "1.7-BD-00".into()),
            ("not_valid_token", "0".into()),
            ("client_type", "STB".into()),
            ("api_signature", "263".into()),
            ("metrics[mac]", device.mac.as_str().into()),
            ("metrics[sn]", Param::from(&device.serial_number)),
            ("metrics[model]", device.stb_type.as_str().into()),
            ("metrics[type]", "STB".into()),
            ("metrics[uid]", uid.into()),
            ("metrics[random]", random),
            ("device_id", Param::from(&device.device_id1)),
            ("device_id2", Param::from(&device.device_id2)),
            ("signature", "".into()),
            ("sn", Param::from(&device.serial_number)),
            ("mac", device.mac.as_str().into()),
            ("token", token.into()),
            ("JsHttpRequest", "1-xml".into()),
        ]
    }

    /// For a request: until the sign-in under way has ended. `was_refused`: it needs the new session.
    async fn wait_for_sign_in(self: &Arc<Self>, was_refused: bool) -> Result<(), Trouble> {
        let signing_in = under_way(self.state().sign_in.as_ref());
        let Some(told) = signing_in else {
            return Ok(());
        };
        match answer_of(told).await {
            Some(Ok(_)) => Ok(()),
            // When the portal is away, the session of before may be back.
            Some(Err(_)) if !was_refused && self.state().token.is_some() => Ok(()),
            // Ended by an admin's action, or its task is gone: whoever asks next makes a new one.
            Some(Err(Trouble::Switched)) | None => self.token(false).await.map(|_| ()),
            Some(Err(trouble)) => Err(trouble),
        }
    }

    /// The token to ask with now, and its session: of the sign-in under way, when there is one. A request
    /// may have stood in line for longer than a token lasts.
    async fn newest_token(self: &Arc<Self>) -> Result<(String, u64), Trouble> {
        self.wait_for_sign_in(false).await?;
        // Within its last minutes too, as in Node: only `token` renews it early.
        let now = self.aged();
        let is_over = self.state().good_token(now).is_none();
        if is_over {
            self.token(false).await?;
        }
        let now = self.aged();
        let state = self.state();
        let token = state.good_token(now);
        let token = token.ok_or(Trouble::SignIn("the session is gone again"))?;
        Ok((token, state.session))
    }

    /// After the portal refused `question` in the session `used`: signs in again if that can help. None:
    /// it can't, the question is refused for itself.
    async fn sign_in_after(
        self: &Arc<Self>,
        used: u64,
        question: &str,
    ) -> Result<Option<Again>, Trouble> {
        let now = self.now();
        let is_taken = {
            let mut state = self.state();
            if under_way(state.sign_in.as_ref()).is_some() || state.session != used {
                return Ok(Some(Again::Newer));
            }
            let (proven_at, taken_again) = (state.proven_at, state.taken_again_ms);
            let age = proven_at.map_or(u64::MAX, |at| now.saturating_sub(at));
            let is_new = age < FRESH_SESSION_MS.max(taken_again);
            if is_new {
                let first = &mut state.refused_question;
                let is_same = *first.get_or_insert_with(|| question.to_string()) == *question;
                if is_same || age < taken_again {
                    return Ok(None);
                }
            }
            // Before the session goes: others may still play with it.
            state.brake.check(now)?;
            state.replaced = state.token.take();
            state.known = None; // refused, at least this question: a handshake comes first
            state.is_taken_sign_in = is_new || taken_again > TAKEN_AGAIN_MS;
            state.is_taken_sign_in
        };
        self.token(true).await?;
        Ok(Some(if is_taken { Again::Taken } else { Again::Newer }))
    }

    /// getExpiry: the day the subscription ends as the portal writes it, or `null`. Never kept, and a
    /// failure is `null` too.
    pub async fn expiry(self: &Arc<Self>) -> Given {
        let slot = self.slot();
        let json = self.expiry_date().await;
        let json = json.unwrap_or_else(|| "null".into());
        Given { json, slot }
    }

    async fn expiry_date(self: &Arc<Self>) -> Option<Arc<str>> {
        self.check_free().ok()?;
        let now = self.aged();
        let current = self.state().good_token(now);
        let token = match current {
            Some(token) => token,
            None => self.token(false).await.ok()?,
        };
        let device = &self.profile;
        let params: Params = vec![
            ("type", "stb".into()),
            ("action", "get_profile".into()),
            ("hd", "1".into()),
            ("num_banks", "2".into()),
            ("stb_type", device.stb_type.as_str().into()),
            ("sn", Param::from(&device.serial_number)),
            ("mac", device.mac.as_str().into()),
            ("device_id", Param::from(&device.device_id1)),
            ("device_id2", Param::from(&device.device_id2)),
            ("token", token.as_str().into()),
            ("JsHttpRequest", "1-xml".into()),
        ];
        let (kind, endpoint) = ("stb/get_profile", self.endpoint());
        let answer = self.send(kind, endpoint, &params, Auth::Token(&token), false);
        let answer = answer.await.ok()?;
        let date = member(member(&answer, "js")?, "expire_billing_date")?;
        is_truthy(date).then(|| Arc::from(date))
    }

    // ---- files (provider_downloads.rs) ----------------------------------------------------------

    /// What a file of the portal's own is asked for with: the headers, and what stands in the address.
    pub async fn for_files(
        self: &Arc<Self>,
    ) -> Result<(Vec<(&'static str, String)>, Device), Trouble> {
        self.check_free()?;
        let now = self.aged();
        let good = self.state().good_token(now);
        let token = match good {
            Some(token) => token,
            None => self.token(false).await?,
        };
        let headers = self.headers(&token);
        let mac = self.profile.mac.as_str().into();
        Ok((headers, [("mac", mac), ("token", token.into())]))
    }

    pub fn facts(&self) -> &Facts {
        &self.facts
    }

    pub fn may_reach_home(&self) -> bool {
        self.knobs().home_network_streams
    }

    /// As outboundTraffic.ts names such a request.
    pub fn count_file(&self, is_own: bool) {
        let kind = if is_own {
            "portal other"
        } else {
            "stream or other"
        };
        self.parts.counts.asked(kind);
    }

    /// The address in one of the portal's answers.
    pub fn address_of(&self, cmd: &str) -> Option<String> {
        address_in(cmd, &self.profile.plain_url(), &self.base)
    }

    // ---- questions ------------------------------------------------------------------------------

    /// makeRequest: from what is kept, with whoever asks the same now, or from the portal.
    async fn ask(self: &Arc<Self>, question: Question, way: Way) -> Answered {
        self.check_free()?;
        let key = question.key();
        // A person's request answers the background too, but not the other way round.
        let of_person = format!("person|{key}");
        let of_background = format!("background|{key}");
        let now = self.aged();
        let told = {
            let mut state = self.state();
            state.last_asked_at = self.now();
            if let Some(json) = state.kept_at(&key, now) {
                return Ok(json);
            }
            let mut under = under_way(state.in_flight.get(&of_person));
            if way == Way::Background {
                under = under.or_else(|| under_way(state.in_flight.get(&of_background)));
            }
            match under {
                Some(told) => told,
                None => {
                    let place = match way {
                        Way::Person => of_person,
                        Way::Background => of_background,
                    };
                    let (me, its_place) = (self.clone(), place.clone());
                    let told = shared(async move {
                        let answer = me.ask_portal(&question, way, &key).await;
                        me.state().in_flight.remove(&its_place);
                        answer
                    });
                    state.in_flight.insert(place, told.clone());
                    told
                }
            }
        };
        let answer = answer_of(told).await;
        answer.unwrap_or(Err(Trouble::Unreadable("the request was given up")))
    }

    async fn ask_portal(self: &Arc<Self>, question: &Question, way: Way, key: &str) -> Answered {
        let began = self.now();
        let mut attempt = 1;
        let mut again = None;
        loop {
            self.wait_for_sign_in(attempt > 1).await?;
            let now = self.aged();
            let is_over = self.state().good_token(now).is_none();
            if is_over {
                self.token(false).await?;
            }
            self.check_breaker()?;
            let sent = Mutex::new(None);
            let (me, its_sent) = (self, &sent);
            let send = move |background| me.in_turn(question, key, its_sent, background);
            let got = self.parts.paces.run(&self.base, (way, true), send).await;
            let went = locked(&sent).take();
            let Some(used) = went else {
                // It did not go out: another request brought the answer meanwhile, the profile was
                // switched, there is no session, the portal wants quiet, or the breaker opened.
                return got;
            };
            let trouble = match got {
                Ok(json) if json.starts_with(REFUSAL) => {
                    self.count(question, true, None);
                    if attempt < ATTEMPTS {
                        again = self.sign_in_after(used, key).await?;
                        if again.is_some() {
                            attempt += 1;
                            continue;
                        }
                    }
                    Trouble::Unauthorized
                }
                Ok(json) => {
                    self.count(question, true, None);
                    self.count_link(question, began, true);
                    self.answered(question, key, &json, again);
                    let is_link = question.link_kind().is_some();
                    return Ok(if is_link { with_address(json) } else { json });
                }
                // Switched while it waited to go out again.
                Err(Trouble::Switched) => return Err(Trouble::Switched),
                Err(trouble) => trouble,
            };
            self.count(question, false, trouble.status());
            self.count_link(question, began, false);
            if trouble.is_refusal() {
                if again == Some(Again::Taken) {
                    // Refused in the session just made too: signing in did not help.
                    let mut state = self.state();
                    let doubled = state.taken_again_ms * 2;
                    state.taken_again_ms = doubled.min(TAKEN_AGAIN_LONGEST_MS);
                }
                if attempt < ATTEMPTS && trouble != Trouble::Unauthorized {
                    again = self.sign_in_after(used, key).await?;
                    if again.is_some() {
                        attempt += 1;
                        continue;
                    }
                }
            }
            return Err(trouble);
        }
    }

    fn check_breaker(&self) -> Result<(), Trouble> {
        let (now, knobs) = (self.now(), self.knobs());
        if self.state().breaker.is_open(now, &knobs) {
            return Err(Trouble::Open);
        }
        Ok(())
    }

    fn answered(&self, question: &Question, key: &str, json: &Arc<str>, again: Option<Again>) {
        let now = self.aged();
        let mut state = self.state();
        // A page, or nothing, says neither that the portal is well nor what was asked for.
        if is_answer(json) {
            state.breaker.success();
            state.refused_question = None;
            if again == Some(Again::Taken) {
                state.taken_again_ms = TAKEN_AGAIN_MS;
            }
        }
        if let Some(for_ms) = question.kept_for() {
            let for_ms = if is_kept(json) { for_ms } else { NO_LIST_MS };
            state.keep(key, json.clone(), now, for_ms);
        }
    }

    fn count(&self, question: &Question, ok: bool, status: Option<u16>) {
        let category = category_of(question.kind, question.action);
        self.parts.counts.outcome(category, ok, status);
    }

    fn count_link(&self, question: &Question, began: u64, ok: bool) {
        if let Some(kind) = question.link_kind() {
            let took = self.now().saturating_sub(began);
            self.parts.counts.link(kind, took, ok);
        }
    }

    /// Sends it when one of the five places is free. A retry after a failure keeps its place, as in Node.
    async fn in_turn(
        self: &Arc<Self>,
        question: &Question,
        key: &str,
        sent: &Mutex<Sent>,
        background: bool,
    ) -> Answered {
        let _turn = self.parts.turns.take().await;
        // It may have opened while this waited for its turn.
        self.check_breaker()?;
        let now = self.aged();
        let kept = self.state().kept_at(key, now);
        if background && let Some(kept) = kept {
            // A person has asked for it meanwhile.
            return Ok(kept);
        }
        let mut params: Params = Vec::with_capacity(question.params.len() + 2);
        params.push(("type", question.kind.into()));
        params.push(("action", question.action.into()));
        params.extend(question.params.iter().cloned());
        let name = format!("{}/{}", question.kind, question.action);
        let auth = Auth::Session(sent);
        let sending = self.send(&name, question.endpoint, &params, auth, background);
        let got = sending.await;
        if let Err(trouble) = &got
            && locked(sent).is_some()
        {
            self.note_failure(trouble);
        }
        got
    }

    /// For the breaker. Before the place is given back: who takes it must see that the breaker opened.
    fn note_failure(&self, trouble: &Trouble) {
        // Neither a refusal nor "too many requests" says that the portal is down.
        let is_answered = trouble.is_refusal() || matches!(trouble, Trouble::RateLimited { .. });
        if is_answered || *trouble == Trouble::Switched {
            return;
        }
        let (now, knobs) = (self.now(), self.knobs());
        self.state().breaker.failure(now, &knobs);
    }

    fn question(&self, kind: &'static str, action: &'static str, params: Params) -> Question {
        Question {
            endpoint: self.endpoint(),
            kind,
            action,
            params,
        }
    }

    /// A list, with its ids in the profile's range.
    async fn list(self: &Arc<Self>, slot: u64, question: Question, way: Way) -> Got {
        let json = scoped_answer(self.ask(question, way).await?, slot);
        Ok(Given { json, slot })
    }

    /// An answer as it is.
    async fn untouched(self: &Arc<Self>, slot: u64, question: Question, way: Way) -> Got {
        let json = self.ask(question, way).await?;
        Ok(Given { json, slot })
    }

    // ---- what a provider is asked (src/providers/Provider.ts) ---------------------------------------

    pub async fn channel_groups(self: &Arc<Self>, way: Way) -> Got {
        let question = self.question("itv", "get_genres", Vec::new());
        self.list(self.slot(), question, way).await
    }

    pub async fn channels(self: &Arc<Self>, way: Way) -> Got {
        let question = self.question("itv", "get_all_channels", Vec::new());
        self.list(self.slot(), question, way).await
    }

    pub async fn movie_groups(self: &Arc<Self>, way: Way) -> Got {
        let question = self.question("vod", "get_categories", Vec::new());
        self.list(self.slot(), question, way).await
    }

    /// `{js: [...]}` whichever way the portal gives them; `{js: null}` when it gave no list, which does not say
    /// that it has none.
    pub async fn series_groups(self: &Arc<Self>, way: Way) -> Got {
        let slot = self.slot();
        let question = self.question("series", "get_categories", Vec::new());
        let json = self.ask(question, way).await?;
        let js = member(&json, "js").unwrap_or("null");
        let list = if is_list(js) {
            Some(js)
        } else {
            member(js, "data").filter(|data| is_list(data))
        };
        let list = format!("{{\"js\":{}}}", list.unwrap_or("null"));
        Ok(Given {
            json: scoped_answer(list.into(), slot),
            slot,
        })
    }

    pub async fn movies(self: &Arc<Self>, ask: ListAsk, way: Way) -> Got {
        self.titles(ask, way).await
    }

    /// The same question: a portal tells films and series apart in its answer. (Node also passes on what
    /// else it is given here, `token` and the rest of a query, which no portal knows.)
    pub async fn series(self: &Arc<Self>, ask: ListAsk, way: Way) -> Got {
        self.titles(ask, way).await
    }

    async fn titles(self: &Arc<Self>, ask: ListAsk, way: Way) -> Got {
        let slot = self.slot();
        let id = |id: Param, other: &str| own_id(or_default(id, other), slot);
        let mut params: Params = vec![
            ("category", id(ask.category, "*")),
            ("genre", "*".into()),
            ("p", ask.page),
            (
                "sortby",
                filled(ask.sort).map_or_else(|| "added".into(), Param::Text),
            ),
            ("movie_id", id(ask.movie_id, "0")),
            ("season_id", id(ask.season_id, "0")),
            ("episode_id", id(ask.episode_id, "0")),
        ];
        if let Some(search) = filled(ask.search) {
            params.push(("search", search.into()));
        }
        let question = self.question("vod", "get_ordered_list", params);
        self.list(slot, question, way).await
    }

    /// getEPG: a channel's programmes; `date` ("2027-01-15"): of that day.
    pub async fn guide(self: &Arc<Self>, channel: &str, date: Option<&str>, way: Way) -> Got {
        let slot = self.slot();
        let channel = Param::Text(portal_id(channel, slot));
        let question = match date.filter(|date| !date.is_empty()) {
            Some(date) => {
                let params = vec![("ch_id", channel), ("date", date.into())];
                self.question("itv", "get_epg", params)
            }
            None => self.question("epg", "get_all_program_for_ch", vec![("ch_id", channel)]),
        };
        self.untouched(slot, question, way).await
    }

    /// A channel's play link; `times`: of a past programme, from and to in seconds.
    pub async fn channel_link(self: &Arc<Self>, cmd: &str, times: Option<(u64, u64)>) -> Got {
        let mut params: Params = vec![("cmd", cmd.into()), ("disable_ad", "0".into())];
        if let Some((start, end)) = times.filter(|(start, end)| *start > 0 && *end > 0) {
            params.push(("start_time", start.to_string().into()));
            params.push(("end_time", end.to_string().into()));
        }
        let question = self.question("itv", "create_link", params);
        self.untouched(self.slot(), question, Way::Person).await
    }

    pub async fn movie_link(self: &Arc<Self>, ask: LinkAsk) -> Got {
        let slot = self.slot();
        let series = js_number(&own_id(ask.series.clone(), slot));
        let params: Params = vec![
            ("force_ch_link_check", "0".into()),
            ("disable_ad", "0".into()),
            ("download", or_default(ask.download.clone(), "0")),
            ("forced_storage", "".into()),
            ("series", series.into()),
            ("cmd", self.command_of(ask, slot).into()),
        ];
        let question = self.question("vod", "create_link", params);
        self.untouched(slot, question, Way::Person).await
    }

    pub async fn series_link(self: &Arc<Self>, ask: LinkAsk) -> Got {
        let slot = self.slot();
        let params: Params = vec![
            ("force_ch_link_check", "0".into()),
            ("disable_ad", "0".into()),
            ("download", or_default(ask.download.clone(), "0")),
            ("forced_stop_range", "".into()),
            ("series", own_id(ask.series.clone(), slot)),
            ("cmd", self.command_of(ask, slot).into()),
        ];
        let question = self.question("vod", "create_link", params);
        self.untouched(slot, question, Way::Person).await
    }

    /// The command given, else the one a portal makes of an id.
    fn command_of(&self, ask: LinkAsk, slot: u64) -> String {
        if let Some(cmd) = ask.cmd.filter(|cmd| !cmd.is_empty()) {
            return cmd;
        }
        let id = own_id(ask.id, slot);
        let id = id.as_key();
        if self.profile.context_path.is_empty() {
            return id.to_string();
        }
        format!("/media/file_{id}.mpg")
    }

    /// getVodLinkByCmd: nobody asks for it today.
    pub async fn command_link(self: &Arc<Self>, cmd: &str, series: Param) -> Got {
        let params: Params = vec![
            ("cmd", cmd.into()),
            ("series", or_default(series, "0")),
            ("force_ch_link_check", "0".into()),
            ("disable_ad", "0".into()),
            ("download", "0".into()),
            ("forced_storage", "".into()),
        ];
        let mut question = self.question("vod", "create_link", params);
        question.endpoint = LOAD;
        self.untouched(self.slot(), question, Way::Person).await
    }

    /// cmdPlayer.ts cmdPlayerV2: an address for a live channel; one search at a time for the same channel
    /// (and programme). Only an answer without a link is asked for again and again, up to ten times a
    /// second apart; a 5xx once more. None: there is none.
    pub async fn live_address(
        self: &Arc<Self>,
        cmd: &str,
        times: Option<(u64, u64)>,
    ) -> Option<String> {
        let key = match times {
            Some((start, end)) => format!("{cmd}_{start}_{end}"),
            None => cmd.to_string(),
        };
        let told = {
            let mut state = self.state();
            match under_way(state.live_links.get(&key)) {
                Some(told) => told,
                None => {
                    let (me, its_key, cmd) = (self.clone(), key.clone(), cmd.to_string());
                    let told = shared(async move {
                        let address = me.look_for_address(&cmd, times).await;
                        me.state().live_links.remove(&its_key);
                        address
                    });
                    state.live_links.insert(key, told.clone());
                    told
                }
            }
        };
        answer_of(told).await.flatten()
    }

    async fn look_for_address(
        self: &Arc<Self>,
        cmd: &str,
        times: Option<(u64, u64)>,
    ) -> Option<String> {
        let mut failed_once = false;
        for attempt in 1..=LINK_TRIES {
            match self.channel_link(cmd, times).await {
                Ok(given) => {
                    let js = member(&given.json, "js").unwrap_or("null");
                    match member(js, "cmd").filter(|cmd| is_truthy(cmd)) {
                        Some(address) if address.starts_with('"') => return plain_text(address),
                        // No text, so no address; Node does not ask again either.
                        Some(_) => return None,
                        None => {}
                    }
                }
                Err(Trouble::Status(500..)) if !failed_once => failed_once = true,
                Err(_) => return None,
            }
            if attempt < LINK_TRIES {
                self.parts.clock.sleep(LINK_PAUSE_MS).await;
            }
        }
        crate::log(serde_json::json!({ "event": "portal_gave_no_live_address" }));
        None
    }

    /// clearCache, and an edit of the profile that leaves the device as it is: what is kept is forgotten,
    /// whatever failed before counts no more, the session goes on.
    pub fn forget(&self) {
        let now = self.aged();
        let mut state = self.state();
        self.start_over(&mut state);
        state.kept.clear();
        state.in_flight.clear();
        state.random = "".into();
        if let Some(token) = state.good_token(now) {
            state.set_token(token, now);
        }
        drop(state);
        self.parts.paces.lift(&self.base);
    }

    /// isIdle: nothing asked for longer than `ms`, and nothing under way.
    pub fn is_idle(&self, ms: u64) -> bool {
        let quiet = self.now().saturating_sub(self.state().last_asked_at);
        self.parts.turns.busy() == 0 && quiet > ms
    }
}

/// Held by the task that signs in: when it dies, the next one does not start at once. The portal may have
/// got its handshake, and what kills one may kill the next.
struct Watch {
    session: Arc<Session>,
    generation: u64,
    has_ended: bool,
}

impl Drop for Watch {
    fn drop(&mut self) {
        if self.has_ended {
            return;
        }
        let now = self.session.now();
        // Ended by an admin's action: that is another generation.
        if let Ok(mut state) = self.session.wanted(self.generation) {
            let wait = state.brake.failed(Failure::Refused, 0, now);
            drop(state);
            crate::log(serde_json::json!({
                "event": "provider_sign_in_died", "next_try_in_ms": wait,
            }));
        }
    }
}

pub fn own_id(id: Param, slot: u64) -> Param {
    match id {
        Param::Text(id) => Param::Text(portal_id(&id, slot)),
        other => other,
    }
}

/// A link's address alone. Some portals put a player's name before it ("ffmpeg http://…"): taken for an
/// address so, a film would be taken for a channel's command, and asked for again. "http://localhost/…" is
/// no address but such a command. None: it is as it should be.
pub fn address_alone(cmd: &str) -> Option<&str> {
    let is_word = |c: char| c.is_ascii_alphanumeric() || c == '_';
    let cmd = cmd.trim_start_matches(is_js_space);
    let player = &cmd[..cmd.find(|c| !is_word(c))?];
    let rest = &cmd[player.len()..];
    let link = rest.trim_start_matches(is_js_space);
    let is_named = player.starts_with(|c: char| c.is_ascii_alphabetic()) && link.len() < rest.len();
    let after = |text: &'_ str, start: &str| -> Option<usize> {
        let head = text.get(..start.len())?;
        head.eq_ignore_ascii_case(start).then_some(start.len())
    };
    let host = &link[after(link, "http://").or(after(link, "https://"))?..];
    let is_command = after(host, "localhost").is_some_and(|end| !host[end..].starts_with(is_word));
    (is_named && !is_command).then_some(link)
}

fn is_js_space(c: char) -> bool {
    crate::settings::js_trim(c.encode_utf8(&mut [0; 4])).is_empty()
}

/// The same in a create_link's answer, for everybody who asks for links.
fn with_address(json: Arc<str>) -> Arc<str> {
    let mut json = json;
    let js = place_of(&json, 0, "js").map(|js| js.start);
    for at in [js, Some(0)].into_iter().flatten() {
        let Some(cmd) = place_of(&json, at, "cmd") else {
            continue;
        };
        let text = Some(&json[cmd.clone()]).filter(|cmd| cmd.starts_with('"'));
        let Some(text) = text.and_then(plain_text) else {
            continue;
        };
        if let Some(link) = address_alone(&text) {
            let (before, after) = (&json[..cmd.start], &json[cmd.end..]);
            json = format!("{before}{}{after}", quoted(link)).into();
        }
    }
    json
}

/// A sign-in call's answer: an object. A page or nothing is none, and "Authorization failed." a refusal.
fn answered(json: Arc<str>) -> Answered {
    match json.as_bytes().first() {
        Some(b'{' | b'[') => Ok(json),
        _ if json.starts_with(REFUSAL) => Err(Trouble::Unauthorized),
        _ => Err(Trouble::NotReady),
    }
}

/// A handshake's proper answer that holds no token.
const NO_TOKEN: Trouble = Trouble::SignIn("no token in the portal's answer");

/// The names of an answer's fields, for the log: never what is in them (stalker.ts fieldsOf).
fn fields_of(json: &str) -> String {
    let is_plain = |c: char| c.is_ascii_alphanumeric() || matches!(c, '_' | '.' | '-');
    let shown = |key: std::ops::Range<usize>| -> String {
        let name = plain_text(&json[key]).unwrap_or_default();
        let name = name.chars().take(40);
        name.map(|c| if is_plain(c) { c } else { '?' }).collect()
    };
    if let Some(fields) = members(json, 0) {
        let names = fields.take(20).map(|(key, _)| shown(key));
        return format!("{{{}}}", names.collect::<Vec<_>>().join(", "));
    }
    match entries(json, 0) {
        Some(list) => format!("a list of {}", list.count()),
        None if json == "null" => "null".into(),
        None => "a plain value".into(),
    }
}

fn log_renewal() {
    crate::log(serde_json::json!({ "event": "provider_session_renewed" }));
}

fn log_trouble(event: &str, trouble: &Trouble) {
    crate::log(serde_json::json!({ "event": event, "why": format!("{trouble:?}") }));
}

#[cfg(test)]
#[path = "provider_stalker_tests.rs"]
pub mod tests;
