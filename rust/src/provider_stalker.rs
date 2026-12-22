//! The client of a Stalker portal (src/providers/stalker.ts), with what stands around it in Node: the
//! ids of the profile (profileIds.ts), the pace (portalPace.ts), the retries of its HTTP client
//! (httpClient.ts) and the live link's ten tries (cmdPlayer.ts). rust/tests/cases/provider-stalker.json
//! records what Node asks a portal, when, and what it makes of the answers.
//!
//! What must stay true:
//! - **One account is one device.** While this runs with `Power::On`, Node asks the portal nothing.
//! - **One sign-in at a time**, whoever needs it: all others wait for it and then use its session. The
//!   token is kept in `tokens` (provider_profile.rs) as Node keeps it.
//! - **Equal questions at the same moment are one request** (lists and play links), on a task of its own:
//!   a viewer who leaves does not take the answer from the others. Links are never kept; lists are, for
//!   as long as in Node.
//! - **What a session began ends with its profile** (`switch`): nothing more goes to the old portal, and
//!   its token is not written over the new one's.
//! - No address, command or token goes in the log. An answer holds all three: `Given` has no Debug.
//!
//! Fewer requests than Node, on purpose (provider_stalker_tests.rs has a test for each, and `rust` in
//! the recording says what is asked instead):
//! - a refusal that comes in after another request has signed in again does not sign in once more;
//! - a request takes the session's token when it goes out, at every try, and waits for a sign-in that is
//!   under way then. Node takes it before the request queues, and so asks with one that was refused
//!   meanwhile;
//! - after a switch, waiting requests are not sent to the old portal, which Node does with the new
//!   profile's MAC, and their answers are not kept as the new profile's;
//! - only the status 401 or 403 is a refusal; Node also takes an error whose text holds those digits (a
//!   port 4013).
//!
//! Not here: the watchdog, which Node never starts.

#![allow(dead_code)] // wired by the lead

use crate::catalog_build_json::{number_of, push_number};
use crate::provider_counts::{Counts, category_of};
use crate::provider_door::{self, Op, ProviderDoor};
use crate::provider_ids::{portal_id, scoped_answer};
use crate::provider_json::{is_list, is_truthy, member, plain_text};
use crate::provider_pace::{Breaker, Clock, Knobs, KnobsNow, Paces, Turns, Way, locked};
use crate::provider_profile::{Kind, Profile, Tokens};
use crate::provider_wire::{Param, Trouble, Wire, WireAsk, header_text, query};
use crate::upstream::Facts;
use hyper::header::{self, HeaderName};
use serde_json::Value;
use std::collections::HashMap;
use std::future::Future;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex, MutexGuard};
use tokio::sync::oneshot;

/// Requests to the portal at once.
const AT_ONCE: usize = 5;
const TOKEN_MS: u64 = 3600 * 1000;
/// A token asked for by hand is renewed when it has no more than this left.
const NEAR_END_MS: u64 = 5 * 60 * 1000;
const LISTS_MS: u64 = 6 * 3600 * 1000;
const PAGES_MS: u64 = 10 * 60 * 1000;
/// What is out of date is thrown away this often.
const SWEEP_MS: u64 = 60 * 1000;
/// A request goes out once more after a new sign-in.
const ATTEMPTS: u32 = 2;
const LINK_TRIES: u32 = 10;
const LINK_PAUSE_MS: u64 = 1000;
/// A request a person waits for, refused with 429, goes out again after 10 to 30 seconds.
const LIMITED_MS: u64 = 10_000;
const LIMITED_SPREAD: f64 = 20_001.0;
/// After a network failure: this, then twice as long each time.
const RETRY_MS: u64 = 1000;

const LOAD: &str = "/server/load.php";
const ROOT: &str = "/portal.php";
const AGENT: &str = "Mozilla/5.0 (QtEmbedded; U; Linux; C) AppleWebKit/533.3 (KHTML, like Gecko) MAG250 stbapp rv:2.7.3-r7-250 Safari/533.3";
const FIRMWARE: &str = "ImageDescription: 0.2.18-r14-pub-250; ImageDate: Fri Jan 15 15:20:44 EET 2016; PORTAL version: 5.1.0; API Version: JS API version: 328; STB API version: 134; Player Engine version: 0x566";
const HARDWARE: &str = "500482917046b738ac8dea718bc1e8c3";
/// How the text begins that a portal gives, with status 200, when it does not know the session.
const REFUSAL: &str = "\"Authorization failed.";

type Params = Vec<(&'static str, Param)>;
type Answered = Result<Arc<str>, Trouble>;
type SignedIn = Result<String, Trouble>;

/// An answer under way: who comes to it stands in line, and the line is served in order.
pub(crate) struct Told<T>(Arc<Mutex<Line<T>>>);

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
pub(crate) fn shared<T: Clone + Send + Sync + 'static>(
    work: impl Future<Output = T> + Send + 'static,
) -> Told<T> {
    let told = Told(Arc::new(Mutex::new(Line::Waiting(Vec::new()))));
    let telling = Telling(told.clone());
    tokio::spawn(async move { telling.tell(work.await) });
    told
}

/// None: the task ended without an answer.
pub(crate) async fn answer_of<T: Clone>(told: Told<T>) -> Option<T> {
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
pub(crate) fn under_way<T>(told: Option<&Told<T>>) -> Option<Told<T>> {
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
fn param_of(value: Option<&Value>) -> Param {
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
fn js_number(value: &Param) -> String {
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
    /// The session's, as it is when the request goes out.
    Session(&'a Mutex<Sent>),
}

/// What a request went out with; None: it did not.
type Sent = Option<String>;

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

struct Token {
    text: String,
    until: u64,
}

struct Kept {
    json: Arc<str>,
    until: u64,
}

struct State {
    token: Option<Token>,
    /// What the handshake gave besides the token: a value the profile call sends back.
    random: Param,
    /// The device's number at the portal, from its profile.
    uid: String,
    sign_in: Option<Told<SignedIn>>,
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
            random: "".into(),
            uid: String::new(),
            sign_in: None,
            in_flight: HashMap::new(),
            live_links: HashMap::new(),
            kept: HashMap::new(),
            swept_at: 0,
            breaker: Breaker::default(),
            last_asked_at: 0,
        }
    }

    fn token_at(&self, now: u64) -> Option<&Token> {
        self.token.as_ref().filter(|token| token.until >= now)
    }

    fn set_token(&mut self, text: String, now: u64) {
        let until = now + TOKEN_MS;
        self.token = Some(Token { text, until });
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
}

/// What outlives a profile.
struct Parts {
    wire: Arc<dyn Wire>,
    clock: Arc<dyn Clock>,
    tokens: Arc<dyn Tokens>,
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
        tokens: Arc<dyn Tokens>,
        knobs: KnobsNow,
    ) -> Self {
        Stalker {
            parts: Arc::new(Parts {
                paces: Paces::new(clock.clone(), knobs.clone()),
                turns: Turns::new(AT_ONCE),
                counts: Counts::default(),
                wire,
                clock,
                tokens,
                knobs,
            }),
            session: Mutex::new(None),
        }
    }

    /// Takes the active profile (at the start, after a switch, after an edit), as serverManager.ts
    /// initProvider does: lists are forgotten, the stored token is used. None, or a profile of another
    /// kind: there is no portal. Reads the database: not for a thread that serves requests.
    pub fn switch(&self, profile: Option<Profile>) {
        let mut current = locked(&self.session);
        let old = current.take();
        if let Some(old) = &old {
            old.closed.store(true, Ordering::Release);
        }
        *current = profile
            .filter(|profile| profile.kind == Kind::Stalker)
            .map(|profile| Session::start(&self.parts, profile, old.as_deref()));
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
}

impl ProviderDoor for Stalker {
    /// `TmdbSeason` is not a question for a portal: whoever wires this asks Node for it.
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
            Op::TmdbSeason => return Answer::Failed(None),
        };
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
    base: String,
    facts: Arc<Facts>,
    closed: AtomicBool,
    state: Mutex<State>,
}

impl Session {
    fn start(parts: &Arc<Parts>, profile: Profile, before: Option<&Session>) -> Arc<Session> {
        let mut state = State::new();
        if let Some(token) = parts.tokens.stored() {
            state.set_token(token, parts.clock.now());
        }
        // The same device goes on under its number.
        if let Some(before) = before.filter(|b| b.profile.is_same_device(&profile)) {
            state.uid = before.state().uid.clone();
        }
        Arc::new(Session {
            parts: parts.clone(),
            base: profile.base_url(),
            facts: Arc::new(profile.facts()),
            profile,
            closed: AtomicBool::new(false),
            state: Mutex::new(state),
        })
    }

    fn state(&self) -> MutexGuard<'_, State> {
        locked(&self.state)
    }

    fn now(&self) -> u64 {
        self.parts.clock.now()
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

    /// stalker.ts getPhpUrl.
    fn endpoint(&self) -> &'static str {
        if self.profile.context_path.is_empty() {
            ROOT
        } else {
            LOAD
        }
    }

    // ---- requests -------------------------------------------------------------------------------

    fn headers(&self, token: &str) -> Vec<(HeaderName, String)> {
        let device = &self.profile;
        let model = match device.stb_type.as_str() {
            "" => "MAG250",
            model => model,
        };
        let mac = &device.mac;
        let mut headers = vec![
            (header::ACCEPT, "*/*".to_string()),
            (header::CONTENT_TYPE, "application/json".to_string()),
            (header::USER_AGENT, AGENT.to_string()),
            (
                HeaderName::from_static("x-user-agent"),
                format!("model={model};link=wifi;mac={mac};pkg=2.24.0-r19-250"),
            ),
            (
                header::COOKIE,
                format!("mac={mac}; stb_lang=en; timezone=Europe/London"),
            ),
            (header::AUTHORIZATION, format!("Bearer {token}")),
            // Node names br too, which nothing here unpacks.
            (header::ACCEPT_ENCODING, "gzip, deflate".to_string()),
            // Stalker's own spelling.
            (HeaderName::from_static("referrer"), self.base.clone()),
        ];
        if let Some(serial) = &device.serial_number {
            headers.push((HeaderName::from_static("sn"), serial.clone()));
        }
        for (_, value) in &mut headers {
            *value = header_text(value);
        }
        headers
    }

    /// stalker.ts httpRequest with httpClient.ts's retries. `background`: a 429 or a failure is not
    /// tried again here, the queue does that.
    async fn send(
        self: &Arc<Self>,
        kind: &str,
        endpoint: &str,
        params: &Params,
        auth: Auth<'_>,
        background: bool,
    ) -> Answered {
        let name = format!("portal {kind}");
        let url = format!("{}{endpoint}?{}", self.base, query(params));
        let timeout_ms = self.knobs().provider_timeout_ms;
        let mut retries = 0;
        loop {
            self.check_open()?;
            let headers = match auth {
                Auth::Token(token) => self.headers(token),
                Auth::Session(sent) => {
                    *locked(sent) = None;
                    let token = self.newest_token().await?;
                    // It may have waited for that.
                    self.check_open()?;
                    let headers = self.headers(&token);
                    *locked(sent) = Some(token);
                    headers
                }
            };
            let ask = WireAsk {
                url: url.clone(),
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
            self.parts.counts.contact(answered, self.now());
            let (trouble, wait) = match got {
                Ok(reply) if reply.status == 200 => return Ok(reply.data),
                Ok(reply) if reply.status == 429 => {
                    let retry_after = reply.retry_after;
                    let more = (self.parts.clock.random() * LIMITED_SPREAD) as u64;
                    (Trouble::RateLimited { retry_after }, LIMITED_MS + more)
                }
                Ok(reply) => return Err(Trouble::Status(reply.status)),
                Err(broken) if !broken.is_retried => return Err(Trouble::Broken(broken)),
                Err(broken) => (Trouble::Broken(broken), RETRY_MS << retries.min(10)),
            };
            // Node's client looks at the setting from the second one on: with 0 there is one retry.
            if background || (retries > 0 && retries >= self.knobs().api_retries) {
                return Err(trouble);
            }
            retries += 1;
            self.parts.clock.sleep(wait).await;
        }
    }

    // ---- the session ----------------------------------------------------------------------------

    /// getToken: the session's token, signed in for when there is none or it ends soon. `refresh`: a
    /// renewed one in any case.
    pub async fn token(self: &Arc<Self>, refresh: bool) -> SignedIn {
        let now = self.now();
        let told = {
            let mut state = self.state();
            if !refresh
                && let Some(token) = state.token_at(now)
                && token.until > now + NEAR_END_MS
            {
                return Ok(token.text.clone());
            }
            self.sign_in(&mut state)
        };
        self.signed_in(told).await
    }

    /// The token to ask with now: of the sign-in under way, when there is one.
    async fn newest_token(self: &Arc<Self>) -> SignedIn {
        let signing_in = under_way(self.state().sign_in.as_ref());
        if let Some(told) = signing_in {
            return self.signed_in(told).await;
        }
        match self.current_token() {
            Some(token) => Ok(token),
            None => self.token(false).await,
        }
    }

    /// fetchNewToken (GET /api/v2/get-token): a handshake now.
    pub async fn new_token(self: &Arc<Self>) -> SignedIn {
        let told = {
            let mut state = self.state();
            state.token = None;
            self.sign_in(&mut state)
        };
        self.signed_in(told).await
    }

    async fn signed_in(&self, told: Told<SignedIn>) -> SignedIn {
        let answer = answer_of(told).await;
        answer.unwrap_or(Err(Trouble::SignIn("signing in was given up")))
    }

    /// The sign-in under way, or a new one.
    fn sign_in(self: &Arc<Self>, state: &mut State) -> Told<SignedIn> {
        if let Some(told) = under_way(state.sign_in.as_ref()) {
            return told;
        }
        let me = self.clone();
        let told = shared(async move {
            let answer = me.renew_or_shake_hands().await;
            let mut state = me.state();
            if answer.is_err() {
                state.token = None;
            }
            state.sign_in = None;
            drop(state);
            answer
        });
        state.sign_in = Some(told.clone());
        told
    }

    async fn renew_or_shake_hands(self: &Arc<Self>) -> SignedIn {
        if self.current_token().is_some() {
            match self.renew().await {
                Ok(token) => return Ok(token),
                Err(Trouble::Switched) => return Err(Trouble::Switched),
                Err(trouble) => log_trouble("provider_session_not_renewed", &trouble),
            }
        }
        self.state().token = None;
        let got = self.shake_hands().await;
        if let Err(trouble) = &got {
            log_trouble("provider_sign_in_failed", trouble);
        }
        got
    }

    async fn shake_hands(self: &Arc<Self>) -> SignedIn {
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
        let answer = self
            .send(
                "stb/handshake",
                self.endpoint(),
                &params,
                Auth::Token(""),
                false,
            )
            .await?;
        // The profile may have been switched: its token must not take the place of the new one's.
        self.check_open()?;
        let js = member(&answer, "js").unwrap_or("null");
        let token = member(js, "token")
            .filter(|token| is_truthy(token))
            .and_then(plain_text)
            .ok_or(Trouble::SignIn("no token in the portal's answer"))?;
        let random = match member(js, "random") {
            None => Param::Undefined,
            Some("null") => Param::Null,
            Some(random) => plain_text(random).map_or(Param::Null, Param::Text),
        };
        {
            let now = self.now();
            let mut state = self.state();
            state.random = random;
            state.set_token(token.clone(), now);
        }
        self.parts.tokens.keep(&token);
        self.renew().await
    }

    /// __refreshToken: the device's profile, which makes the token good for another hour; asked for
    /// again when the portal wants the second step.
    async fn renew(self: &Arc<Self>) -> SignedIn {
        let mut step = "0";
        loop {
            let token = self.current_token();
            let token = token.ok_or(Trouble::SignIn("no token to renew"))?;
            let params = self.profile_params(&token, step);
            let answer = self
                .send(
                    "stb/get_profile",
                    self.endpoint(),
                    &params,
                    Auth::Token(&token),
                    false,
                )
                .await?;
            self.check_open()?;
            let js = member(&answer, "js").filter(|js| is_truthy(js));
            let js = js.ok_or(Trouble::SignIn("no profile in the portal's answer"))?;
            let of = |name: &str| member(js, name).filter(|value| is_truthy(value));
            let uid = of("id").or_else(|| of("uid")).and_then(plain_text);
            if let Some(uid) = uid {
                self.state().uid = uid;
            }
            if matches!(member(js, "blocked"), Some("1" | "\"1\"")) {
                return Err(Trouble::SignIn("the portal has blocked the account"));
            }
            if member(js, "status") == Some("2") && step == "0" {
                step = "1";
                continue;
            }
            let now = self.now();
            self.state().set_token(token.clone(), now);
            return Ok(token);
        }
    }

    fn profile_params(&self, token: &str, step: &str) -> Params {
        let device = &self.profile;
        let (uid, random) = {
            let state = self.state();
            (state.uid.clone(), state.random.clone())
        };
        let seconds = self.now() / 1000;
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

    /// Signs in again for a request the portal refused with the token `used`, unless that is under way
    /// or has been done since.
    fn sign_in_after(self: &Arc<Self>, used: &str) {
        let now = self.now();
        let mut state = self.state();
        let is_under_way = under_way(state.sign_in.as_ref()).is_some();
        let is_done = state.token_at(now).is_some_and(|token| token.text != used);
        if !is_under_way && !is_done {
            state.token = None;
            // Who asks next waits for it.
            let _ = self.sign_in(&mut state);
        }
    }

    fn current_token(&self) -> Option<String> {
        let now = self.now();
        let state = self.state();
        state.token_at(now).map(|token| token.text.clone())
    }

    /// getExpiry: the day the subscription ends as the portal writes it, or `null`. Never kept, and a
    /// failure is `null` too.
    pub async fn expiry(self: &Arc<Self>) -> Given {
        Given {
            json: self.expiry_date().await.unwrap_or_else(|| "null".into()),
            slot: self.profile.slot,
        }
    }

    async fn expiry_date(self: &Arc<Self>) -> Option<Arc<str>> {
        let token = match self.current_token() {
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
        let answer = self
            .send(
                "stb/get_profile",
                self.endpoint(),
                &params,
                Auth::Token(&token),
                false,
            )
            .await
            .ok()?;
        let date = member(member(&answer, "js")?, "expire_billing_date")?;
        is_truthy(date).then(|| Arc::from(date))
    }

    // ---- questions ------------------------------------------------------------------------------

    /// makeRequest: from what is kept, with whoever asks the same now, or from the portal.
    async fn ask(self: &Arc<Self>, question: Question, way: Way) -> Answered {
        self.check_open()?;
        let key = question.key();
        let now = self.now();
        let told = {
            let mut state = self.state();
            state.last_asked_at = now;
            if let Some(json) = state.kept_at(&key, now) {
                return Ok(json);
            }
            match under_way(state.in_flight.get(&key)) {
                Some(told) => told,
                None => {
                    let (me, its_key) = (self.clone(), key.clone());
                    let told = shared(async move {
                        let answer = me.ask_portal(&question, way, &its_key).await;
                        me.state().in_flight.remove(&its_key);
                        answer
                    });
                    state.in_flight.insert(key, told.clone());
                    told
                }
            }
        };
        let answer = answer_of(told).await;
        answer.unwrap_or(Err(Trouble::SignIn("the request was given up")))
    }

    async fn ask_portal(self: &Arc<Self>, question: &Question, way: Way, key: &str) -> Answered {
        let began = self.now();
        let mut attempt = 1;
        loop {
            let signing_in = self.state().sign_in.clone();
            if let Some(told) = signing_in {
                self.signed_in(told).await?;
            }
            if self.current_token().is_none() {
                self.token(false).await?;
                // As in Node, who began the sign-in goes after those who waited for it.
                tokio::task::yield_now().await;
            }
            if self.is_breaker_open() {
                return Err(Trouble::Open);
            }
            let sent = Mutex::new(None);
            let (me, its_sent) = (self, &sent);
            let send = move |background| me.in_turn(question, its_sent, background);
            let got = self.parts.paces.run(&self.base, way, send).await;
            let used = match (locked(&sent).take(), &got) {
                (Some(used), _) => used,
                // It never went out: the profile was switched, or there is no session to ask with.
                (None, Err(trouble)) => return Err(trouble.clone()),
                (None, Ok(_)) => String::new(),
            };
            let trouble = match got {
                Ok(json) if json.starts_with(REFUSAL) => {
                    self.count(question, true, None);
                    if attempt < ATTEMPTS {
                        attempt += 1;
                        self.sign_in_after(&used);
                        continue;
                    }
                    Trouble::Unauthorized
                }
                Ok(json) => {
                    self.count(question, true, None);
                    self.count_link(question, began, true);
                    self.answered(question, key, &json);
                    return Ok(json);
                }
                // Switched while it waited to go out again.
                Err(Trouble::Switched) => return Err(Trouble::Switched),
                Err(trouble) => trouble,
            };
            self.count(question, false, trouble.status());
            self.count_link(question, began, false);
            if trouble.is_refusal() {
                if attempt < ATTEMPTS {
                    attempt += 1;
                    self.sign_in_after(&used);
                    continue;
                }
            } else if !matches!(trouble, Trouble::RateLimited { .. }) {
                // Neither a refusal nor "too many requests" says that the portal is down.
                let (now, knobs) = (self.now(), self.knobs());
                self.state().breaker.failure(now, &knobs);
            }
            return Err(trouble);
        }
    }

    fn is_breaker_open(&self) -> bool {
        let (now, knobs) = (self.now(), self.knobs());
        self.state().breaker.is_open(now, &knobs)
    }

    fn answered(&self, question: &Question, key: &str, json: &Arc<str>) {
        let now = self.now();
        let mut state = self.state();
        state.breaker.success();
        if let Some(for_ms) = question.kept_for() {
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

    /// Sends it when one of the five places is free. A retry keeps its place, as in Node.
    async fn in_turn(
        self: &Arc<Self>,
        question: &Question,
        sent: &Mutex<Sent>,
        background: bool,
    ) -> Answered {
        let _turn = self.parts.turns.take().await;
        let uid = self.state().uid.clone();
        let mut params: Params = Vec::with_capacity(question.params.len() + 4);
        params.push(("type", question.kind.into()));
        params.push(("action", question.action.into()));
        params.extend(question.params.iter().cloned());
        params.push(("uid", uid.into()));
        params.push(("JsHttpRequest", "1-xml".into()));
        let name = format!("{}/{}", question.kind, question.action);
        let auth = Auth::Session(sent);
        self.send(&name, question.endpoint, &params, auth, background)
            .await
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
    async fn list(self: &Arc<Self>, question: Question, way: Way) -> Got {
        let slot = self.profile.slot;
        let json = scoped_answer(self.ask(question, way).await?, slot);
        Ok(Given { json, slot })
    }

    /// An answer as it is.
    async fn untouched(self: &Arc<Self>, question: Question, way: Way) -> Got {
        let slot = self.profile.slot;
        let json = self.ask(question, way).await?;
        Ok(Given { json, slot })
    }

    fn own_id(&self, id: Param) -> Param {
        match id {
            Param::Text(id) => Param::Text(portal_id(&id, self.profile.slot)),
            other => other,
        }
    }

    // ---- what a provider is asked (src/providers/Provider.ts) ---------------------------------------

    pub async fn channel_groups(self: &Arc<Self>, way: Way) -> Got {
        let question = self.question("itv", "get_genres", Vec::new());
        self.list(question, way).await
    }

    pub async fn channels(self: &Arc<Self>, way: Way) -> Got {
        let question = self.question("itv", "get_all_channels", Vec::new());
        self.list(question, way).await
    }

    pub async fn movie_groups(self: &Arc<Self>, way: Way) -> Got {
        let question = self.question("vod", "get_categories", Vec::new());
        self.list(question, way).await
    }

    /// `{js: [...]}` whichever way the portal gives them.
    pub async fn series_groups(self: &Arc<Self>, way: Way) -> Got {
        let question = self.question("series", "get_categories", Vec::new());
        let json = self.ask(question, way).await?;
        let js = member(&json, "js").unwrap_or("null");
        let list = if is_list(js) {
            Some(js)
        } else {
            member(js, "data").filter(|data| is_list(data))
        };
        let list = format!("{{\"js\":{}}}", list.unwrap_or("[]"));
        let slot = self.profile.slot;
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
        let id = |id: Param, other: &str| self.own_id(or_default(id, other));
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
        self.list(question, way).await
    }

    /// getEPG: a channel's programmes; `date` ("2027-01-15"): of that day.
    pub async fn guide(self: &Arc<Self>, channel: &str, date: Option<&str>, way: Way) -> Got {
        let channel = Param::Text(portal_id(channel, self.profile.slot));
        let question = match date.filter(|date| !date.is_empty()) {
            Some(date) => {
                let params = vec![("ch_id", channel), ("date", date.into())];
                self.question("itv", "get_epg", params)
            }
            None => self.question("epg", "get_all_program_for_ch", vec![("ch_id", channel)]),
        };
        self.untouched(question, way).await
    }

    /// A channel's play link; `times`: of a past programme, from and to in seconds.
    pub async fn channel_link(self: &Arc<Self>, cmd: &str, times: Option<(u64, u64)>) -> Got {
        let mut params: Params = vec![("cmd", cmd.into()), ("disable_ad", "0".into())];
        if let Some((start, end)) = times.filter(|(start, end)| *start > 0 && *end > 0) {
            params.push(("start_time", start.to_string().into()));
            params.push(("end_time", end.to_string().into()));
        }
        let question = self.question("itv", "create_link", params);
        self.untouched(question, Way::Person).await
    }

    pub async fn movie_link(self: &Arc<Self>, ask: LinkAsk) -> Got {
        let series = js_number(&self.own_id(ask.series.clone()));
        let params: Params = vec![
            ("force_ch_link_check", "0".into()),
            ("disable_ad", "0".into()),
            ("download", or_default(ask.download.clone(), "0")),
            ("forced_storage", "".into()),
            ("series", series.into()),
            ("cmd", self.command_of(ask).into()),
        ];
        let question = self.question("vod", "create_link", params);
        self.untouched(question, Way::Person).await
    }

    pub async fn series_link(self: &Arc<Self>, ask: LinkAsk) -> Got {
        let params: Params = vec![
            ("force_ch_link_check", "0".into()),
            ("disable_ad", "0".into()),
            ("download", or_default(ask.download.clone(), "0")),
            ("forced_stop_range", "".into()),
            ("series", self.own_id(ask.series.clone())),
            ("cmd", self.command_of(ask).into()),
        ];
        let question = self.question("vod", "create_link", params);
        self.untouched(question, Way::Person).await
    }

    /// The command given, else the one a portal makes of an id.
    fn command_of(&self, ask: LinkAsk) -> String {
        if let Some(cmd) = ask.cmd.filter(|cmd| !cmd.is_empty()) {
            return cmd;
        }
        let id = self.own_id(ask.id);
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
        self.untouched(question, Way::Person).await
    }

    /// cmdPlayer.ts cmdPlayerV2: an address for a live channel, in up to ten tries a second apart; one
    /// search at a time for the same channel (and programme). None: the portal gives none.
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
                Err(Trouble::Switched) => return None,
                Err(_) => {}
            }
            if attempt < LINK_TRIES {
                self.parts.clock.sleep(LINK_PAUSE_MS).await;
            }
        }
        crate::front::log(serde_json::json!({ "event": "portal_gave_no_live_address" }));
        None
    }

    /// clearCache: what is kept is forgotten, the session goes on.
    pub fn forget(&self) {
        let now = self.now();
        let mut state = self.state();
        state.kept.clear();
        state.in_flight.clear();
        state.random = "".into();
        let token = state.token_at(now).map(|token| token.text.clone());
        if let Some(token) = token {
            state.set_token(token, now);
        }
    }

    /// isIdle: nothing asked for longer than `ms`, and nothing under way.
    pub fn is_idle(&self, ms: u64) -> bool {
        let quiet = self.now().saturating_sub(self.state().last_asked_at);
        self.parts.turns.busy() == 0 && quiet > ms
    }
}

fn log_trouble(event: &str, trouble: &Trouble) {
    crate::front::log(serde_json::json!({ "event": event, "why": format!("{trouble:?}") }));
}

#[cfg(test)]
#[path = "provider_stalker_tests.rs"]
mod tests;
