//! Replays rust/tests/cases/provider-stalker.json: every request at its millisecond, every answer, the
//! counts and the pace afterwards. The clock is the test's own, so half an hour takes no time, and the
//! portal is in this process. Then what Rust does otherwise than Node, on purpose.

use super::*;
use crate::provider_json::{quoted, read_body};
use crate::provider_pace::{Later, Pause, Pauses};
use crate::provider_wire::{Broken, CUT, PACKED_AS_BR, Reply, TOO_SLOW};
use serde_json::json;
use std::collections::BTreeMap;
use std::sync::atomic::AtomicU64;
use tokio::sync::oneshot;

/// More turns than any chain of wake-ups here needs.
const TURNS: usize = 200;
const START: u64 = 1_800_000_000_000;

/// All that can go on without the clock does.
pub(crate) async fn settle() {
    for _ in 0..TURNS {
        tokio::task::yield_now().await;
    }
}

pub(crate) struct TestClock {
    now: AtomicU64,
    /// The clock on the wall is ahead by this.
    slept: AtomicU64,
    number: AtomicU64,
    sleepers: Mutex<BTreeMap<(u64, u64), oneshot::Sender<()>>>,
}

impl TestClock {
    pub(crate) fn at(now: u64) -> Arc<TestClock> {
        Arc::new(TestClock {
            now: AtomicU64::new(now),
            slept: AtomicU64::new(0),
            number: AtomicU64::new(0),
            sleepers: Mutex::default(),
        })
    }

    pub(crate) fn next(&self) -> Option<u64> {
        let sleepers = locked(&self.sleepers);
        sleepers.keys().next().map(|(at, _)| *at)
    }

    /// Goes to `at` and wakes who is due, in the order they went to sleep for.
    pub(crate) fn go_to(&self, at: u64) {
        self.now.fetch_max(at, Ordering::SeqCst);
        let due = {
            let mut sleepers = locked(&self.sleepers);
            let later = sleepers.split_off(&(at + 1, 0));
            std::mem::replace(&mut *sleepers, later)
        };
        for wake in due.into_values() {
            let _ = wake.send(());
        }
    }

    /// Lets `ms` pass without waking anybody.
    pub(crate) fn skip(&self, ms: u64) {
        self.now.fetch_add(ms, Ordering::SeqCst);
    }

    /// The machine sleeps for `ms`: only the clock on the wall goes on.
    fn sleeps(&self, ms: u64) {
        self.slept.fetch_add(ms, Ordering::SeqCst);
    }

    /// Lets `ms` pass, one wake-up after the other.
    pub(crate) async fn pass(&self, ms: u64) {
        let end = self.now() + ms;
        settle().await;
        while let Some(next) = self.next().filter(|next| *next <= end) {
            self.go_to(next);
            settle().await;
        }
        self.go_to(end);
        settle().await;
    }
}

impl Clock for TestClock {
    fn now(&self) -> u64 {
        self.now.load(Ordering::SeqCst)
    }

    fn wall(&self) -> u64 {
        self.now() + self.slept.load(Ordering::SeqCst)
    }

    fn sleep(&self, ms: u64) -> Later<()> {
        let (wake, woken) = oneshot::channel();
        let number = self.number.fetch_add(1, Ordering::SeqCst);
        locked(&self.sleepers).insert((self.now() + ms, number), wake);
        Box::pin(async move {
            let _ = woken.await;
        })
    }

    /// As the recording's.
    fn random(&self) -> f64 {
        0.5
    }
}

/// What is kept over a restart.
#[derive(Default)]
pub(crate) struct TestMemory {
    session: Mutex<Option<Stored>>,
    /// Whose it is; None: the first who asks for it.
    device: Mutex<Option<String>>,
    pause: Mutex<Option<(String, Pause)>>,
    sign_in: Mutex<Option<(String, SignInNote)>>,
    /// Nothing reaches the disk.
    is_full: AtomicBool,
}

impl TestMemory {
    fn tokens(&self) -> Vec<String> {
        let session = locked(&self.session);
        session.iter().map(|kept| kept.token.clone()).collect()
    }
}

impl Memory for TestMemory {
    fn sign_in(&self, device: &str) -> Result<Option<SignInNote>, String> {
        let kept = locked(&self.sign_in).clone();
        let kept = kept.filter(|(whose, _)| whose == device);
        Ok(kept.map(|(_, note)| note))
    }

    fn keep_sign_in(&self, device: &str, note: &SignInNote) -> Later<bool> {
        let is_kept = !self.is_full.load(Ordering::SeqCst);
        if is_kept {
            *locked(&self.sign_in) = Some((device.to_string(), note.clone()));
        }
        Box::pin(async move { is_kept })
    }

    fn session(&self, device: &str) -> Result<Option<Stored>, String> {
        let mut whose = locked(&self.device);
        let is_its = *whose.get_or_insert_with(|| device.to_string()) == *device;
        Ok(locked(&self.session).clone().filter(|_| is_its))
    }

    fn keep_session(&self, device: &str, session: &Stored) {
        *locked(&self.device) = Some(device.to_string());
        *locked(&self.session) = Some(session.clone());
    }
}

impl Pauses for TestMemory {
    fn pause(&self, portal: &str) -> Option<Pause> {
        let kept = locked(&self.pause).clone();
        kept.filter(|(whose, _)| whose == portal)
            .map(|(_, pause)| pause)
    }

    fn keep_pause(&self, portal: &str, pause: &Pause) {
        *locked(&self.pause) = Some((portal.to_string(), pause.clone()));
    }
}

#[derive(Clone)]
struct Said {
    after: u64,
    what: Result<Reply, Broken>,
}

fn said(after: u64, status: u16, body: &str) -> Said {
    let reply = Reply {
        status,
        retry_after: None,
        data: read_body(body.into()).unwrap(),
    };
    Said {
        after,
        what: Ok(reply),
    }
}

/// A request as the recording writes it: when, where to, with which token.
type Heard = (u64, String, String);
type Says = Box<dyn Fn(&Heard) -> Said + Send + Sync>;

/// What must hold whatever a portal does, seen from its side.
#[derive(Default)]
struct Rules {
    /// The active profile's portal: "portal.invalid:80/". "": not looked at.
    active: String,
    /// The token of the last session there is.
    newest: String,
    /// From a handshake's request to the end of the profile call after it.
    is_signing_in: bool,
    broken: Vec<String>,
}

impl Rules {
    fn asked(&mut self, heard: &Heard) {
        let (_, to, token) = heard;
        if !to.starts_with(&self.active) {
            self.broken
                .push(format!("not the active portal: {heard:?}"));
        }
        if to.contains("action=handshake") {
            self.is_signing_in = true;
        } else if !to.contains("action=get_profile") {
            if *token != self.newest {
                self.broken.push(format!("not the newest token: {heard:?}"));
            }
            if self.is_signing_in {
                self.broken
                    .push(format!("asked while signing in: {heard:?}"));
            }
        }
    }

    fn answered(&mut self, to: &str, data: Option<&str>) {
        if !to.starts_with(&self.active) {
            return;
        }
        if to.contains("action=get_profile") {
            self.is_signing_in = false;
        } else if to.contains("action=handshake") {
            let token = data
                .and_then(|data| member(data, "js"))
                .and_then(|js| member(js, "token"))
                .filter(|token| is_truthy(token))
                .and_then(plain_text);
            match token {
                Some(token) => self.newest = token,
                None => self.is_signing_in = false,
            }
        }
    }
}

struct TestPortal {
    clock: Arc<TestClock>,
    began: u64,
    rules: Arc<Mutex<Rules>>,
    heard: Mutex<Vec<Heard>>,
    says: Says,
}

impl TestPortal {
    fn heard(&self) -> Vec<Heard> {
        locked(&self.heard).clone()
    }
}

impl Wire for TestPortal {
    fn send(&self, ask: WireAsk) -> Later<Result<Reply, Broken>> {
        let now = self.clock.now();
        let url = ask.url.strip_prefix("http://").unwrap();
        let token = ask.headers.iter().find(|(n, _)| *n == "Authorization");
        let token = token.unwrap().1.as_str();
        // As the recording: without a token the word itself is left.
        let token = token.strip_prefix("Bearer ").unwrap_or(token);
        let heard = (
            now - self.began,
            with_time_named(url, self.clock.wall()),
            token.into(),
        );
        let said = (self.says)(&heard);
        locked(&self.rules).asked(&heard);
        let (rules, to) = (self.rules.clone(), heard.1.clone());
        locked(&self.heard).push(heard);
        let in_time = said.after < ask.timeout_ms;
        let wait = self.clock.sleep(said.after.min(ask.timeout_ms));
        Box::pin(async move {
            wait.await;
            let what = if in_time { said.what } else { Err(TOO_SLOW) };
            let data = what.as_ref().ok().map(|reply| &*reply.data);
            locked(&rules).answered(&to, data);
            what
        })
    }
}

/// `timestamp=<seconds>` as `timestamp=NOW-<how long ago>`.
fn with_time_named(url: &str, now: u64) -> String {
    const NAME: &str = "&timestamp=";
    let Some((before, rest)) = url.split_once(NAME) else {
        return url.to_string();
    };
    let (seconds, after) = rest.split_once('&').unwrap();
    let ago = now / 1000 - seconds.parse::<u64>().unwrap();
    format!("{before}{NAME}NOW-{ago}&{after}")
}

pub(crate) fn broken_of(code: &str) -> Broken {
    match code {
        "ECONNRESET" => Broken::new("ECONNRESET", true, true),
        "ECONNREFUSED" => Broken::new("ECONNREFUSED", true, true),
        "ENOTFOUND" => Broken::new("ENOTFOUND", true, true),
        "EHOSTUNREACH" => Broken::new("EHOSTUNREACH", true, true),
        "ETIMEDOUT" => Broken::new("ETIMEDOUT", false, true),
        "ERR_ADDRESS_REFUSED" => Broken::new("ERR_ADDRESS_REFUSED", false, false),
        "HPE_INVALID_CONSTANT" => Broken::new("HPE_INVALID_CONSTANT", true, false),
        "CUT" => Broken {
            status: Some(200),
            ..CUT
        },
        other => panic!("{other}"),
    }
}

pub(crate) fn profile_of(changes: &Value, slot: u64) -> Profile {
    let text = |name: &str| changes.get(name).map(crate::settings::js_string);
    Profile {
        id: 1,
        slot,
        kind: Kind::Stalker,
        hostname: text("hostname").unwrap_or("portal.invalid".into()),
        port: text("port").unwrap_or("80".into()),
        context_path: text("contextPath").unwrap_or("stalker_portal".into()),
        mac: text("mac").unwrap_or("00:1A:79:00:00:01".into()),
        stb_type: text("stbType").unwrap_or("MAG254".into()),
        device_id1: text("deviceId1"),
        device_id2: text("deviceId2"),
        serial_number: text("serialNumber"),
        https: changes["https"] == true,
        username: text("username").unwrap_or("ann".into()),
        password: text("password").unwrap_or("word".into()),
        m3u_url: text("m3uUrl").unwrap_or_default(),
        xmltv_url: text("xmltvUrl").unwrap_or_default(),
        user_agent: text("userAgent").unwrap_or_default(),
        is_direct: true,
    }
}

fn knobs_of(changes: &Value) -> Knobs {
    let mut knobs = Knobs::default();
    let number =
        |name: &str, usual: u64| changes.get(name).and_then(Value::as_u64).unwrap_or(usual);
    knobs.provider_timeout_ms = number("providerTimeoutMs", knobs.provider_timeout_ms);
    knobs.api_retries = number("apiRetries", u64::from(knobs.api_retries)) as u32;
    knobs.background_gap_ms = number("portalBackgroundGapMs", knobs.background_gap_ms);
    knobs.breaker_failures = number("cbFailureThreshold", u64::from(knobs.breaker_failures)) as u32;
    knobs.breaker_window_ms = number("cbFailureWindowMs", knobs.breaker_window_ms);
    knobs.breaker_cooldown_ms = number("cbCooldownMs", knobs.breaker_cooldown_ms);
    knobs
}

struct World {
    clock: Arc<TestClock>,
    portal: Arc<TestPortal>,
    memory: Arc<TestMemory>,
    stalker: Arc<Stalker>,
}

impl World {
    /// Takes the profile; from here on only its portal may be asked.
    fn goes_to(&self, profile: Profile) {
        let portal = profile.base_url();
        let portal = portal.strip_prefix("http://").unwrap();
        locked(&self.portal.rules).active = format!("{portal}/");
        let device = profile.device();
        self.stalker.switch(Some(profile));
        // Another device's session is not for this one.
        let kept = self.memory.session(&device).unwrap();
        locked(&self.portal.rules).newest = kept.map(|kept| kept.token).unwrap_or_default();
    }
}

fn world(began: u64, row: Option<&str>, knobs: Knobs, says: Says) -> World {
    let clock = TestClock::at(began);
    let portal = Arc::new(TestPortal {
        clock: clock.clone(),
        began,
        rules: Arc::new(Mutex::new(Rules {
            newest: row.unwrap_or_default().to_string(),
            ..Rules::default()
        })),
        heard: Mutex::default(),
        says,
    });
    let memory = Arc::new(TestMemory::default());
    *locked(&memory.session) = row.map(|token| Stored {
        token: token.to_string(),
        at: began,
        uid: String::new(),
        random: "".into(),
        packs_as_br: false,
    });
    let stalker = Stalker::new(
        portal.clone(),
        clock.clone(),
        memory.clone(),
        Arc::new(move || knobs.clone()),
    );
    World {
        clock,
        portal,
        memory,
        stalker: Arc::new(stalker),
    }
}

/// One step, answered as the recording writes it.
async fn answer(session: Arc<Session>, op: String, args: Value, way: Way) -> Value {
    let text = |name: &str| args.get(name).and_then(Value::as_str);
    let number = |name: &str| args.get(name).and_then(Value::as_u64);
    let times = number("start").zip(number("end"));
    let cmd = text("cmd").unwrap_or_default();
    let ok = |json: String| json!({ "ok": json });
    let signed = |got: SignedIn| got.map(|token| quoted(&token));
    let given = |got: Got| got.map(|given| given.json.to_string());
    let got = match op.as_str() {
        "channel_groups" => given(session.channel_groups(way).await),
        "channels" => given(session.channels(way).await),
        "movie_groups" => given(session.movie_groups(way).await),
        "series_groups" => given(session.series_groups(way).await),
        "channel_link" => given(session.channel_link(cmd, times).await),
        "epg" => {
            let channel = text("id").unwrap();
            given(session.guide(channel, text("date"), way).await)
        }
        "movies" => given(session.movies(ListAsk::from_args(&args), way).await),
        "series" => given(session.series(ListAsk::from_args(&args), way).await),
        "movie_link" => given(session.movie_link(LinkAsk::from_args(&args)).await),
        "series_link" => given(session.series_link(LinkAsk::from_args(&args)).await),
        "vod_link" => {
            let series = param_of(args.get("series"));
            given(session.command_link(cmd, series).await)
        }
        "expiry" => Ok(session.expiry().await.json.to_string()),
        "token" => signed(session.token(args["refresh"] == true).await),
        // A failure is no token.
        "new_token" => Ok(signed(session.new_token().await).unwrap_or("null".into())),
        "clear" => {
            session.forget();
            Ok("null".into())
        }
        "idle" => Ok(session.is_idle(number("ms").unwrap()).to_string()),
        "play" => {
            let address = session.live_address(cmd, times).await;
            Ok(address.map_or("null".into(), |address| quoted(&address)))
        }
        other => panic!("{other}"),
    };
    match got {
        Ok(json) => ok(json),
        Err(trouble) if trouble.is_down() => json!({ "down": true }),
        Err(trouble) => json!({ "failed": trouble.status() }),
    }
}

#[tokio::test]
async fn a_portal_is_asked_as_node_asks_it() {
    let file = portalcast_base::testing::cases().join("provider-stalker.json");
    let all: Value = serde_json::from_str(&std::fs::read_to_string(file).unwrap()).unwrap();
    let texts = all["texts"].as_array().unwrap();
    let sequences = all["sequences"].as_array().unwrap();
    assert_eq!(sequences.len(), 345);
    // Every sequence that differs, not the first alone.
    let (mut lines, mut failed) = (Vec::new(), 0);
    for sequence in sequences {
        if let Some(test) = sequence["rust"]["instead"].as_str() {
            // It goes otherwise from its first minutes on: that test says how.
            assert_eq!(test, "after_an_outage_a_viewer_plays_within_two_minutes");
            continue;
        }
        let differ = replay(sequence, texts).await;
        failed += usize::from(!differ.is_empty());
        let name = sequence["name"].as_str().unwrap();
        for what in differ {
            let line: String = format!("{name}: {what}").chars().take(400).collect();
            lines.push(line);
        }
    }
    let count = lines.len();
    lines.truncate(60);
    assert!(
        lines.is_empty(),
        "{failed} sequences differ in {count} points:\n{}",
        lines.join("\n")
    );
}

/// Notes what is otherwise than recorded.
pub(crate) fn compare<T: PartialEq + std::fmt::Debug>(
    differ: &mut Vec<String>,
    what: &str,
    got: T,
    node: T,
) {
    if got != node {
        differ.push(format!("{what}: {got:?}, wanted {node:?}"));
    }
}

/// How each step ended: `{at, ok | down | failed}`.
pub(crate) type Ends = Arc<Mutex<Vec<Value>>>;

pub(crate) fn way_of(step: &Value) -> Way {
    if step["bg"] == true {
        Way::Background
    } else {
        Way::Person
    }
}

/// Starts each step at its time, and lets time pass until all have ended.
pub(crate) async fn run_steps(
    clock: &TestClock,
    began: u64,
    steps: &[Value],
    differ: &mut Vec<String>,
    start: impl Fn(usize, &Value, &Ends),
) -> Vec<Value> {
    let ends = Ends::new(Mutex::new(vec![Value::Null; steps.len()]));
    let mut waiting: Vec<(u64, usize)> = steps
        .iter()
        .enumerate()
        .map(|(i, step)| (began + step["at"].as_u64().unwrap(), i))
        .collect();
    waiting.sort_unstable();
    let mut waiting = waiting.into_iter().peekable();
    loop {
        settle().await;
        if locked(&ends).iter().all(|end| !end.is_null()) {
            break;
        }
        let step = waiting.peek().map(|(at, _)| *at);
        let Some(next) = [step, clock.next()].into_iter().flatten().min() else {
            differ.push("a step has no end".into());
            break;
        };
        clock.go_to(next);
        settle().await;
        while let Some((_, i)) = waiting.next_if(|(at, _)| *at <= clock.now()) {
            start(i, &steps[i], &ends);
        }
    }
    locked(&ends).clone()
}

/// What is recorded: as in Node, but where Rust does better on purpose (`rust` says why).
pub(crate) fn wanted<'a>(sequence: &'a Value, what: &str) -> &'a Value {
    sequence["rust"].get(what).unwrap_or(&sequence[what])
}

/// What is otherwise than recorded.
async fn replay(sequence: &Value, texts: &[Value]) -> Vec<String> {
    let mut differ = Vec::new();
    let began = sequence["begun"].as_u64().unwrap();
    let text_of = |at: &Value| texts[at.as_u64().unwrap() as usize].as_str().unwrap();
    // What is asked, and told; each once.
    let asks = wanted(sequence, "asks")
        .as_array()
        .unwrap()
        .iter()
        .map(|ask| {
            let what = match ask["fail"].as_str() {
                Some(code) => Err(broken_of(code)),
                None => Ok(Reply {
                    status: ask["status"].as_u64().unwrap_or(200) as u16,
                    retry_after: ask["retry"].as_str().map(String::from),
                    data: read_body(text_of(&ask["body"]).into()).unwrap(),
                }),
            };
            let heard: Heard = (
                ask["at"].as_u64().unwrap(),
                text_of(&ask["to"]).to_string(),
                ask["as"].as_str().unwrap().to_string(),
            );
            let after = ask["after"].as_u64().unwrap();
            (heard, Said { after, what })
        });
    let asks: Vec<(Heard, Said)> = asks.collect();
    let left = Arc::new(Mutex::new(asks));
    let not_asked: Arc<Mutex<Vec<String>>> = Arc::default();
    let (its_left, its_not_asked) = (left.clone(), not_asked.clone());
    let says: Says = Box::new(move |heard| {
        let mut left = locked(&its_left);
        match left.iter().position(|(ask, _)| ask == heard) {
            Some(at) => left.remove(at).1,
            None => {
                locked(&its_not_asked).push(format!("not to be asked: {heard:?}"));
                Said {
                    after: 0,
                    what: Err(Broken::new("NOT_RECORDED", false, false)),
                }
            }
        }
    });
    let row = sequence["row"].as_str();
    let world = world(began, row, knobs_of(&sequence["knobs"]), says);
    let slot = sequence["slot"].as_u64().unwrap_or(0);
    // What Node had noted beside the token before the restart (gen-provider-stalker.ts `noted`).
    if let Some(ago) = sequence["noted"]["ago"].as_u64() {
        let mut session = locked(&world.memory.session);
        let session = session.as_mut().unwrap();
        session.at = began - ago;
        session.uid = "77".into();
        session.random = "r1".into();
        let device = sequence["noted"]["device"].as_str();
        *locked(&world.memory.device) = device.map(String::from);
    }
    world.goes_to(profile_of(&sequence["profile"], slot));

    let steps = sequence["steps"].as_array().unwrap();
    let start = |i: usize, step: &Value, ends: &Ends| {
        let op = step["op"].as_str().unwrap().to_string();
        let args = step["args"].clone();
        if op == "switch" {
            let slot = args["slot"].as_u64().unwrap();
            world.goes_to(profile_of(&args["profile"], slot));
            let at = world.clock.now() - began;
            locked(ends)[i] = json!({ "at": at, "ok": "null" });
            return;
        }
        let session = world.stalker.session().unwrap();
        let (clock, ends) = (world.clock.clone(), ends.clone());
        let way = way_of(step);
        tokio::spawn(async move {
            let mut end = answer(session, op, args, way).await;
            end["at"] = (clock.now() - began).into();
            locked(&ends)[i] = end;
        });
    };
    let ends = run_steps(&world.clock, began, steps, &mut differ, start).await;
    for (i, want) in wanted(sequence, "ends")
        .as_array()
        .unwrap()
        .iter()
        .enumerate()
    {
        let mut want = want.clone();
        if want["ok"].is_u64() {
            want["ok"] = text_of(&want["ok"]).into();
        }
        compare(&mut differ, &format!("step {i}"), &ends[i], &want);
    }
    differ.append(&mut locked(&not_asked));
    for (ask, _) in locked(&left).iter() {
        differ.push(format!("not asked: {ask:?}"));
    }
    let row = json!(world.memory.tokens());
    let what = "the stored token";
    compare(&mut differ, what, &row, wanted(sequence, "row_after"));
    compare_counts(&mut differ, sequence, &world);
    // Whatever is recorded for Rust: nothing is asked for more often than Node does, and the rules.
    let mut of_node = BTreeMap::new();
    for ask in sequence["asks"].as_array().unwrap() {
        *of_node.entry(action_in(text_of(&ask["to"]))).or_default() += 1;
    }
    differ.append(&mut asked_more(
        &world.portal,
        of_node,
        &sequence["rust"]["more"],
    ));
    let mut rules = locked(&world.portal.rules);
    differ.append(&mut rules.broken);
    drop(rules);
    differ
}

fn action_in(to: &str) -> &str {
    let action = to.split("action=").nth(1).unwrap_or_default();
    action.split('&').next().unwrap_or_default()
}

/// What the portal was asked for more often than by Node, but for what `more` allows. A renewal is a
/// get_profile where Node has a handshake and a get_profile: these two count together, too.
fn asked_more(portal: &TestPortal, mut node: BTreeMap<&str, u64>, more: &Value) -> Vec<String> {
    const SIGNS_IN: &str = "to sign in";
    let mut rust: BTreeMap<String, u64> = BTreeMap::new();
    for (_, to, _) in portal.heard() {
        *rust.entry(action_in(&to).to_string()).or_default() += 1;
    }
    let of_node = |action: &str| node.get(action).copied().unwrap_or_default();
    let both = of_node("handshake") + of_node("get_profile");
    let profiles = rust.remove("get_profile").unwrap_or_default();
    let handshakes = rust.get("handshake").copied().unwrap_or_default();
    node.insert(SIGNS_IN, both);
    rust.insert(SIGNS_IN.into(), profiles + handshakes);
    let mut out = Vec::new();
    for (action, n) in rust {
        let of_node = node.get(action.as_str()).copied().unwrap_or_default();
        if n > of_node + more[action.as_str()].as_u64().unwrap_or_default() {
            out.push(format!("{action}: {n} times, Node {of_node}"));
        }
    }
    out
}

fn compare_counts(differ: &mut Vec<String>, sequence: &Value, world: &World) {
    let told = world.stalker.counts().take().unwrap_or_default();
    let none = Vec::new();
    let list = |what: &str| told[what].as_array().unwrap_or(&none).clone();
    let mut outcomes: Vec<String> = list("portal")
        .iter()
        .map(|o| json!([o["category"], o["ok"], o["status"], o["n"]]).to_string())
        .collect();
    outcomes.sort();
    let want = wanted(sequence, "metrics").as_array().unwrap().iter();
    let mut want: Vec<String> = want.map(Value::to_string).collect();
    want.sort();
    compare(differ, "metrics", outcomes, want);
    let outbound = told.get("counts").cloned().unwrap_or(json!({}));
    compare(differ, "outbound", &outbound, wanted(sequence, "outbound"));
    let mut links: BTreeMap<String, (u64, u64)> = BTreeMap::new();
    for link in list("links") {
        let kind = link["kind"].as_str().unwrap().to_string();
        let (all, failed) = links.entry(kind).or_default();
        *all += 1;
        *failed += u64::from(link["ok"] == false);
    }
    compare(differ, "links", &json!(links), wanted(sequence, "links"));
    let mut pace = world.stalker.pace();
    pace.sort_unstable();
    let want = wanted(sequence, "pace").as_array().unwrap().iter();
    let mut want: Vec<(u64, u64, u32)> = want
        .map(|p| {
            let of = |i: usize| p[i].as_u64().unwrap();
            (of(0), of(1), of(2) as u32)
        })
        .collect();
    want.sort_unstable();
    compare(differ, "pace", pace, want);
}

// ---- otherwise than Node ------------------------------------------------------------------------

/// Signs in with "new", "new 2"..., and answers `rest` for the others.
fn portal_with(rest: impl Fn(&Heard) -> Said + Send + Sync + 'static) -> Says {
    let shaken = AtomicU64::new(0);
    Box::new(move |heard| {
        if heard.1.contains("action=handshake") {
            let n = shaken.fetch_add(1, Ordering::SeqCst) + 1;
            return said(
                40,
                200,
                &json!({ "js": { "token": format!("new {n}") } }).to_string(),
            );
        }
        if heard.1.contains("action=get_profile") {
            return said(40, 200, r#"{"js":{"id":7}}"#);
        }
        rest(heard)
    })
}

fn count_of(portal: &TestPortal, what: &str) -> usize {
    let heard = portal.heard();
    heard.iter().filter(|heard| heard.1.contains(what)).count()
}

fn page(page: &str) -> ListAsk {
    ListAsk::from_args(&json!({ "category": "12", "page": page }))
}

fn film(id: u64) -> LinkAsk {
    LinkAsk::from_args(&json!({ "id": id, "series": "0" }))
}

fn usual_profile() -> Option<Profile> {
    Some(profile_of(&Value::Null, 0))
}

fn other_profile() -> Option<Profile> {
    Some(profile_of(&json!({ "hostname": "other.invalid" }), 1))
}

/// The first refusal signs in; the second comes when that is done. Node signs in again.
#[tokio::test]
async fn a_late_refusal_uses_the_session_there_is() {
    let says = portal_with(
        |heard| match (heard.2.as_str(), heard.1.contains("&p=2&")) {
            ("old", false) => said(10, 401, ""),
            ("old", true) => said(5000, 200, "Authorization failed."),
            _ => said(10, 200, r#"{"js":{"data":[]}}"#),
        },
    );
    let world = world(START, Some("old"), Knobs::default(), says);
    world.stalker.switch(usual_profile());
    let session = world.stalker.session().unwrap();
    let first = tokio::spawn({
        let session = session.clone();
        async move { session.movies(page("1"), Way::Person).await }
    });
    let second = tokio::spawn(async move { session.movies(page("2"), Way::Person).await });
    world.clock.pass(10_000).await;
    assert!(first.await.unwrap().is_ok());
    assert!(second.await.unwrap().is_ok());
    assert_eq!(count_of(&world.portal, "action=handshake"), 1);
    assert_eq!(world.portal.heard().last().unwrap().2, "new 1");
}

/// A request that waits after a 429 goes out again with the session made meanwhile.
#[tokio::test]
async fn a_retry_carries_the_newest_token() {
    let says = portal_with(
        |heard| match (heard.2.as_str(), heard.1.contains("&p=1&")) {
            ("old", true) => said(10, 429, ""),
            ("old", false) => said(100, 401, ""),
            _ => said(10, 200, r#"{"js":[]}"#),
        },
    );
    let world = world(START, Some("old"), Knobs::default(), says);
    world.goes_to(profile_of(&Value::Null, 0));
    let session = world.stalker.session().unwrap();
    let mut asked = tokio::task::JoinSet::new();
    for n in ["1", "2"] {
        let session = session.clone();
        asked.spawn(async move { session.movies(page(n), Way::Person).await });
    }
    world.clock.pass(60_000).await;
    while let Some(got) = asked.join_next().await {
        assert!(got.unwrap().is_ok());
    }
    assert_eq!(count_of(&world.portal, "action=handshake"), 1);
    assert_eq!(world.portal.heard().len(), 6);
    let rules = locked(&world.portal.rules);
    assert!(rules.broken.is_empty(), "{:?}", rules.broken);
}

/// One request is under way, five more fill the places and one waits, one is in the background's queue.
#[tokio::test]
async fn after_a_switch_the_old_portal_hears_nothing_more() {
    let says = portal_with(|heard| match heard.1.starts_with("portal.invalid") {
        true => said(1000, 401, ""),
        false => said(10, 200, r#"{"js":{"data":[{"id":"5"}]}}"#),
    });
    let world = world(START, Some("old"), Knobs::default(), says);
    world.stalker.switch(usual_profile());
    let session = world.stalker.session().unwrap();
    let mut asked = tokio::task::JoinSet::new();
    for n in 1..=8 {
        let session = session.clone();
        let way = if n > 6 { Way::Background } else { Way::Person };
        asked.spawn(async move { session.movies(page(&n.to_string()), way).await });
    }
    world.clock.pass(500).await;
    let before = world.portal.heard().len();
    assert_eq!(before, 5);
    world.stalker.switch(other_profile());
    world.clock.pass(120_000).await;
    while let Some(got) = asked.join_next().await {
        assert_eq!(got.unwrap().err(), Some(Trouble::Switched));
    }
    // No sign-in at the old portal, and its answer is not the new one's.
    assert_eq!(world.portal.heard().len(), before);
    // The session was the other device's: not used, and not deleted either.
    assert_eq!(world.memory.tokens(), ["old"]);
    let session = world.stalker.session().unwrap();
    let list = tokio::spawn(async move { session.movies(page("1"), Way::Person).await });
    world.clock.pass(1000).await;
    let list = list.await.unwrap().ok().unwrap();
    assert_eq!(world.memory.tokens(), ["new 1"]);
    assert_eq!(list.slot, 1);
    assert_eq!(&*list.json, r#"{"js":{"data":[{"id":"281474976710661"}]}}"#);
}

/// The answer under way at the switch is still the old profile's, in its range.
#[tokio::test]
async fn an_answer_that_comes_after_a_switch_is_the_old_profiles() {
    let says = portal_with(|_| said(1000, 200, r#"{"js":[{"id":"5"}]}"#));
    let world = world(START, Some("old"), Knobs::default(), says);
    world.stalker.switch(usual_profile());
    let session = world.stalker.session().unwrap();
    let list = tokio::spawn(async move { session.channel_groups(Way::Person).await });
    world.clock.pass(500).await;
    world.stalker.switch(other_profile());
    world.clock.pass(1000).await;
    let list = list.await.unwrap().ok().unwrap();
    assert_eq!((list.slot, &*list.json), (0, r#"{"js":[{"id":"5"}]}"#));
    let session = world.stalker.session().unwrap();
    let list = tokio::spawn(async move { session.channel_groups(Way::Person).await });
    world.clock.pass(2000).await;
    assert_eq!(list.await.unwrap().ok().unwrap().slot, 1);
    assert_eq!(count_of(&world.portal, "action=get_genres"), 2);
}

/// A handshake answered after the switch does not take the place of the new portal's token.
#[tokio::test]
async fn a_token_that_comes_after_a_switch_is_not_kept() {
    let says = portal_with(|_| said(10, 200, r#"{"js":[]}"#));
    let world = world(START, None, Knobs::default(), says);
    world.stalker.switch(usual_profile());
    let session = world.stalker.session().unwrap();
    let token = tokio::spawn(async move { session.token(false).await });
    world.clock.pass(20).await;
    world.stalker.switch(other_profile());
    world.clock.pass(1000).await;
    assert_eq!(token.await.unwrap(), Err(Trouble::Switched));
    assert!(world.memory.tokens().is_empty());
    assert_eq!(world.portal.heard().len(), 1);
}

/// A viewer who leaves does not take the answer from the one who asked for the same.
#[tokio::test]
async fn a_shared_request_goes_on_when_one_leaves() {
    let says = portal_with(|_| said(1000, 200, r#"{"js":{"cmd":"ffmpeg http://cdn.invalid/1"}}"#));
    let world = world(START, Some("old"), Knobs::default(), says);
    world.stalker.switch(usual_profile());
    let ask = || {
        let session = world.stalker.session().unwrap();
        tokio::spawn(async move { session.movie_link(film(5)).await })
    };
    let first = ask();
    world.clock.pass(100).await;
    let second = ask();
    world.clock.pass(100).await;
    first.abort();
    world.clock.pass(1000).await;
    assert!(second.await.unwrap().is_ok());
    assert_eq!(world.portal.heard().len(), 1);
}

/// More than have a place wait for one sign-in: it is one, and they are served in the order they came.
#[tokio::test]
async fn one_sign_in_serves_all_who_wait() {
    let says = portal_with(|_| said(10, 200, r#"{"js":[]}"#));
    let world = world(START, None, Knobs::default(), says);
    world.stalker.switch(usual_profile());
    let session = world.stalker.session().unwrap();
    let mut asked = tokio::task::JoinSet::new();
    for n in 0..40 {
        let session = session.clone();
        asked.spawn(async move { session.movies(page(&n.to_string()), Way::Person).await });
    }
    world.clock.pass(10_000).await;
    while let Some(got) = asked.join_next().await {
        assert!(got.unwrap().is_ok());
    }
    let heard = world.portal.heard();
    assert_eq!(count_of(&world.portal, "action=handshake"), 1);
    assert_eq!(count_of(&world.portal, "action=get_profile"), 1);
    // Nobody asked before the sign-in was done.
    assert!(
        heard[2..]
            .iter()
            .all(|(at, _, token)| *at >= 80 && token == "new 1")
    );
    let order = heard[2..]
        .iter()
        .map(|(_, to, _)| to.split("&p=").nth(1).unwrap());
    let order = order.map(|rest| rest.split('&').next().unwrap().parse::<u32>().unwrap());
    let want: Vec<u32> = (0..40).collect();
    assert_eq!(order.collect::<Vec<_>>(), want);
}

/// A task that ends without an answer leaves nobody waiting, and the next one starts anew.
#[tokio::test]
async fn an_answer_that_is_lost_is_none() {
    let told: Told<u8> = shared(std::future::pending());
    assert!(under_way(Some(&told)).is_some());
    let waiting = tokio::spawn(answer_of(told.clone()));
    settle().await;
    // As a task's end does.
    drop(Telling(told.clone()));
    assert_eq!(waiting.await.unwrap(), None);
    assert!(under_way(Some(&told)).is_none());
    assert_eq!(answer_of(told).await, None);
}

/// An edited profile of the same device keeps its number; what was kept is asked for again.
#[tokio::test]
async fn an_edit_of_the_profile_keeps_the_devices_number() {
    let says = portal_with(|_| said(10, 200, r#"{"js":[]}"#));
    let world = world(START, None, Knobs::default(), says);
    for uid in ["&uid=7&", "&uid=7&"] {
        world.stalker.switch(usual_profile());
        let session = world.stalker.session().unwrap();
        let list = tokio::spawn(async move { session.channels(Way::Person).await });
        world.clock.pass(1000).await;
        assert!(list.await.unwrap().is_ok());
        assert!(world.portal.heard().last().unwrap().1.contains(uid));
    }
    assert_eq!(count_of(&world.portal, "action=get_all_channels"), 2);
    assert_eq!(count_of(&world.portal, "action=handshake"), 1);
}

/// An edit that leaves the device as it is, while it signs in: that one is ended, one other follows, and
/// who waited has its session. Two profiles may be one device: the ids are the new one's.
#[tokio::test]
async fn an_edit_while_signing_in_makes_no_second_device() {
    let says = portal_with(|_| said(10, 200, r#"{"js":[{"id":"5"}]}"#));
    let world = world(START, None, Knobs::default(), says);
    world.goes_to(profile_of(&Value::Null, 0));
    let session = world.stalker.session().unwrap();
    let ask =
        |session: Arc<Session>| tokio::spawn(async move { session.channels(Way::Person).await });
    let waiting = ask(session.clone());
    world.clock.pass(20).await;
    world.goes_to(profile_of(&Value::Null, 2));
    let after = world.stalker.session().unwrap();
    assert!(Arc::ptr_eq(&session, &after), "the same session");
    let next = ask(after);
    world.clock.pass(1000).await;
    assert!(waiting.await.unwrap().is_ok());
    assert_eq!(next.await.unwrap().ok().unwrap().slot, 2);
    assert_eq!(count_of(&world.portal, "action=handshake"), 2);
    assert_eq!(count_of(&world.portal, "action=get_profile"), 1);
    assert_eq!(world.memory.tokens(), ["new 2"]);
    let rules = locked(&world.portal.rules);
    assert!(rules.broken.is_empty(), "{:?}", rules.broken);
}

/// The portal is away for an hour, then gives 502 or a maintenance page for two minutes, then is back. A
/// viewer tries every 20 s, as in the recording that says how often Node asks.
#[tokio::test]
async fn after_an_outage_a_viewer_plays_within_two_minutes() {
    const MINUTE: u64 = 60_000;
    let page = "<html>Maintenance</html>";
    let file = portalcast_base::testing::cases().join("provider-stalker.json");
    let all: Value = serde_json::from_str(&std::fs::read_to_string(file).unwrap()).unwrap();
    for (name, status, body) in [("502", 502, ""), ("a maintenance page", 200, page)] {
        let name = format!("an hour away, then {name} for two minutes, then back");
        let mut sequences = all["sequences"].as_array().unwrap().iter();
        let asked = &sequences.find(|s| s["name"] == *name).unwrap()["asked"];
        let asked = asked.as_object().unwrap().iter();
        let of_node = asked.map(|(action, n)| (action.as_str(), n.as_u64().unwrap()));
        let usual =
            portal_with(|_| said(40, 200, r#"{"js":{"cmd":"ffmpeg http://cdn.invalid/1"}}"#));
        let says: Says = Box::new(move |heard| match heard.0 / MINUTE {
            1..=60 => Said {
                after: 40,
                what: Err(broken_of("ECONNREFUSED")),
            },
            61..=62 => said(40, status, body),
            _ => usual(heard),
        });
        let world = world(START, None, Knobs::default(), says);
        world.goes_to(profile_of(&Value::Null, 0));
        let mut plays_from = None;
        for n in 0..=204 {
            let session = world.stalker.session().unwrap();
            let link = tokio::spawn(async move { session.movie_link(film(100 + n)).await });
            world.clock.pass(20_000).await;
            let at = n * 20_000;
            let plays = match link.await.unwrap() {
                Ok(given) => given.json.contains("cdn.invalid"),
                Err(trouble) => {
                    // The app says "not answering", or that this one was refused by the breaker.
                    let is_said = trouble.is_down() || trouble == Trouble::Status(502);
                    assert!(is_said, "{trouble:?} at {at}");
                    false
                }
            };
            if at < MINUTE {
                assert!(plays);
            } else if plays {
                plays_from.get_or_insert(at);
            } else {
                assert_eq!(plays_from, None, "it stopped again at {at}");
            }
        }
        let plays_from = plays_from.unwrap();
        assert!(plays_from <= 65 * MINUTE + 20_000, "from {plays_from}");
        // The session outlives it: one handshake for the evening.
        assert_eq!(count_of(&world.portal, "action=handshake"), 1);
        let more = asked_more(&world.portal, of_node.collect(), &Value::Null);
        assert!(more.is_empty(), "{name}: {more:?}");
        // Its hour was over at 60 minutes: from then on nothing but the renewal goes out.
        let after = world.portal.heard().into_iter();
        let mut after = after.filter(|(at, to, _)| {
            (60 * MINUTE + 80..63 * MINUTE).contains(at) && !to.contains("action=get_profile")
        });
        assert_eq!(after.next(), None);
        let rules = locked(&world.portal.rules);
        assert!(rules.broken.is_empty(), "{:?}", rules.broken);
    }
}

/// A sign-in whose task dies: who waited fails, and nobody signs in for half a minute.
#[tokio::test]
async fn a_sign_in_that_dies_is_not_waited_for() {
    let died = AtomicBool::new(false);
    let usual = portal_with(|_| said(10, 200, r#"{"js":[]}"#));
    let says: Says = Box::new(move |heard| {
        let is_first = !died.swap(true, Ordering::SeqCst);
        assert!(!is_first, "the sign-in dies here");
        usual(heard)
    });
    let world = world(START, None, Knobs::default(), says);
    world.stalker.switch(usual_profile());
    // The request that kills it is not noted.
    for (is_ok, requests, wait) in [(false, 0, 1000), (false, 0, 30_000), (true, 3, 1000)] {
        let session = world.stalker.session().unwrap();
        let list = tokio::spawn(async move { session.channels(Way::Person).await });
        world.clock.pass(wait).await;
        assert_eq!(list.await.unwrap().is_ok(), is_ok);
        assert_eq!(world.portal.heard().len(), requests);
    }
}

/// What the background asks stands in a paused line; a person asks for himself, and the background then
/// takes that answer.
#[tokio::test]
async fn a_person_does_not_wait_for_the_background() {
    let first = AtomicBool::new(true);
    let says = portal_with(move |_| match first.swap(false, Ordering::SeqCst) {
        true => said(10, 429, ""),
        false => said(10, 200, r#"{"js":{"data":[]}}"#),
    });
    let world = world(START, Some("old"), Knobs::default(), says);
    world.stalker.switch(usual_profile());
    let session = world.stalker.session().unwrap();
    let ask = |way: Way| {
        let session = session.clone();
        tokio::spawn(async move { session.movies(page("1"), way).await })
    };
    let background = ask(Way::Background);
    world.clock.pass(1000).await;
    let person = ask(Way::Person);
    world.clock.pass(100).await;
    assert!(person.await.unwrap().is_ok());
    world.clock.pass(100_000).await;
    assert!(background.await.unwrap().is_ok());
    assert_eq!(world.portal.heard().len(), 2);
}

/// The portal asked for an hour: that holds after a restart too, for people and for signing in.
#[tokio::test]
async fn a_pause_goes_on_after_a_restart() {
    let says = portal_with(|_| Said {
        after: 10,
        what: Ok(Reply {
            retry_after: Some("3600".into()),
            ..said(0, 429, "").what.unwrap()
        }),
    });
    let world = world(START, Some("old"), Knobs::default(), says);
    world.stalker.switch(usual_profile());
    let link = |stalker: &Stalker| {
        let session = stalker.session().unwrap();
        tokio::spawn(async move { session.movie_link(film(5)).await })
    };
    let first = link(&world.stalker);
    world.clock.pass(100).await;
    assert_eq!(first.await.unwrap().err().unwrap().status(), Some(429));
    let again = Stalker::new(
        world.portal.clone(),
        world.clock.clone(),
        world.memory.clone(),
        Arc::new(Knobs::default),
    );
    again.switch(usual_profile());
    for (minutes, asked) in [(30, 1), (31, 2)] {
        world.clock.pass(minutes * 60_000).await;
        let tried = link(&again);
        world.clock.pass(100).await;
        assert_eq!(tried.await.unwrap().err().unwrap().status(), Some(429));
        assert_eq!(
            count_of(&world.portal, "action=create_link"),
            asked,
            "after {minutes} more minutes"
        );
    }
}

/// Two were under way: the second answer asks for an hour, within the minute of the first. The hour holds,
/// after a restart too.
#[tokio::test]
async fn a_longer_pause_within_one_is_kept_too() {
    let says = portal_with(|heard| {
        let is_first = heard.1.contains("file_5");
        let (after, wait) = if is_first { (10, "60") } else { (20, "3600") };
        let reply = Reply {
            retry_after: Some(wait.into()),
            ..said(0, 429, "").what.unwrap()
        };
        Said {
            after,
            what: Ok(reply),
        }
    });
    let world = world(START, Some("old"), Knobs::default(), says);
    world.stalker.switch(usual_profile());
    let link = |stalker: &Stalker, id: u64| {
        let session = stalker.session().unwrap();
        tokio::spawn(async move { session.movie_link(film(id)).await })
    };
    let both = [link(&world.stalker, 5), link(&world.stalker, 6)];
    world.clock.pass(100_000).await;
    for one in both {
        assert_eq!(one.await.unwrap().err().unwrap().status(), Some(429));
    }
    let again = Stalker::new(
        world.portal.clone(),
        world.clock.clone(),
        world.memory.clone(),
        Arc::new(Knobs::default),
    );
    again.switch(usual_profile());
    let tried = link(&again, 7);
    world.clock.pass(100).await;
    assert_eq!(tried.await.unwrap().err().unwrap().status(), Some(429));
    assert_eq!(world.portal.heard().len(), 2);
}

/// A portal that packs its answers as `br` when that is offered.
struct PacksAsBr {
    portal: Arc<TestPortal>,
    /// What was asked for, and whether `br` was offered.
    asked: Mutex<Vec<(String, bool)>>,
}

impl Wire for PacksAsBr {
    fn send(&self, ask: WireAsk) -> Later<Result<Reply, Broken>> {
        let codings = ask.headers.iter().find(|(n, _)| *n == "Accept-Encoding");
        let is_offered = codings.unwrap().1.ends_with(", br");
        locked(&self.asked).push((action_in(&ask.url).to_string(), is_offered));
        let answer = self.portal.send(ask);
        Box::pin(async move {
            let answer = answer.await;
            if is_offered {
                return Err(PACKED_AS_BR.in_answer(200));
            }
            answer
        })
    }
}

/// A list is asked for once more without it, a handshake and a play link are not. It is never offered
/// again, after a restart neither.
#[tokio::test]
async fn br_is_offered_once_and_no_link_is_asked_for_twice() {
    let says = || portal_with(|_| said(10, 200, r#"{"js":{"cmd":"ffmpeg http://cdn.invalid/1"}}"#));
    let start = |row: Option<&str>| {
        let world = world(START, row, Knobs::default(), says());
        let wire = Arc::new(PacksAsBr {
            portal: world.portal.clone(),
            asked: Mutex::default(),
        });
        let (clock, memory) = (world.clock.clone(), world.memory.clone());
        let knobs: KnobsNow = Arc::new(Knobs::default);
        let stalker = Stalker::new(wire.clone(), clock, memory, knobs);
        stalker.switch(usual_profile());
        (world, wire, stalker)
    };
    let taken = |wire: &PacksAsBr| {
        let asked = std::mem::take(&mut *locked(&wire.asked));
        let asked = asked.iter().map(|(action, is_offered)| {
            format!("{action}{}", if *is_offered { " br" } else { "" })
        });
        asked.collect::<Vec<_>>().join(", ")
    };
    let link = |stalker: &Stalker, id: u64| {
        let session = stalker.session().unwrap();
        tokio::spawn(async move { session.movie_link(film(id)).await })
    };

    // A play link.
    let (world, wire, stalker) = start(Some("old"));
    let first = link(&stalker, 5);
    world.clock.pass(1000).await;
    assert!(first.await.unwrap().err().unwrap().is_down());
    assert_eq!(taken(&wire), "create_link br");
    let second = link(&stalker, 5);
    world.clock.pass(1000).await;
    assert!(second.await.unwrap().is_ok());
    assert_eq!(taken(&wire), "create_link");
    let (clock, memory) = (world.clock.clone(), world.memory.clone());
    let again = Stalker::new(wire.clone(), clock, memory, Arc::new(Knobs::default));
    again.switch(usual_profile());
    let third = link(&again, 6);
    world.clock.pass(1000).await;
    assert!(third.await.unwrap().is_ok());
    assert_eq!(taken(&wire), "create_link");

    // A list.
    let (world, wire, stalker) = start(Some("old"));
    let session = stalker.session().unwrap();
    let list = tokio::spawn(async move { session.channels(Way::Person).await });
    world.clock.pass(1000).await;
    assert!(list.await.unwrap().is_ok());
    assert_eq!(taken(&wire), "get_all_channels br, get_all_channels");

    // A handshake: the next try is half a minute later.
    let (world, wire, stalker) = start(None);
    for (is_ok, asked) in [
        (false, "handshake br"),
        (false, ""),
        (true, "handshake, get_profile, create_link"),
    ] {
        let one = link(&stalker, 5);
        world.clock.pass(16_000).await;
        assert_eq!(one.await.unwrap().is_ok(), is_ok);
        assert_eq!(taken(&wire), asked);
    }
    assert!(locked(&world.memory.session).as_ref().unwrap().packs_as_br);
}

/// The server started again: the same portal, the same disk.
fn started_again(world: &World) -> Stalker {
    let again = Stalker::new(
        world.portal.clone(),
        world.clock.clone(),
        world.memory.clone(),
        Arc::new(Knobs::default),
    );
    again.start(usual_profile());
    again
}

/// A film's link asked for, and `ms` later whether it came.
async fn plays(world: &World, stalker: &Stalker, ms: u64) -> bool {
    let session = stalker.session().unwrap();
    let link = tokio::spawn(async move { session.movie_link(film(5)).await });
    world.clock.pass(ms).await;
    link.await.unwrap().is_ok()
}

/// The server dies while its handshake is under way, at every start: the portal sees one now and then,
/// ever less often, and not one at each start.
#[tokio::test]
async fn a_server_that_dies_again_and_again_does_not_sign_in_each_time() {
    let world = world(
        START,
        None,
        Knobs::default(),
        portal_with(|_| said(10, 200, r#"{"js":{"cmd":"ffmpeg http://cdn.invalid/1"}}"#)),
    );
    // A start every two seconds, for ten minutes.
    for _ in 0..300 {
        let stalker = started_again(&world);
        assert!(!plays_until_it_dies(&world, &stalker).await);
        world.clock.pass(1980).await;
    }
    let handshakes = count_of(&world.portal, "action=handshake");
    assert!((4..=6).contains(&handshakes), "{handshakes} in ten minutes");
    // It stays up: the wait is over some time, and then all is well.
    let stalker = started_again(&world);
    world.clock.pass(31 * 60_000).await;
    assert!(plays(&world, &stalker, 1000).await);
    let note = world.memory.sign_in(&profile_of(&Value::Null, 0).device());
    assert!(
        note == Ok(Some(SignInNote::default())),
        "nothing is left of it"
    );
}

/// Twenty milliseconds: the handshake has gone out, its answer has not come.
async fn plays_until_it_dies(world: &World, stalker: &Stalker) -> bool {
    let session = stalker.session().unwrap();
    let link = tokio::spawn(async move { session.movie_link(film(5)).await });
    world.clock.pass(20).await;
    let stop = stalker.stop(0);
    let time = async { world.clock.pass(0).await };
    tokio::join!(stop, time);
    settle().await;
    link.is_finished() && link.await.unwrap().is_ok()
}

/// The handshake was answered, the profile call was not: the next start goes on with that token.
#[tokio::test]
async fn a_cut_after_the_handshake_costs_no_second_one() {
    let says = portal_with(|_| said(10, 200, r#"{"js":{"cmd":"ffmpeg http://cdn.invalid/1"}}"#));
    let world = world(START, None, Knobs::default(), says);
    let stalker = started_again(&world);
    let session = stalker.session().unwrap();
    let cut = tokio::spawn(async move { session.movie_link(film(5)).await });
    world.clock.pass(60).await;
    tokio::join!(stalker.stop(0), async { world.clock.pass(0).await });
    assert!(cut.await.unwrap().is_err());
    assert!(world.memory.tokens().is_empty());
    let stalker = started_again(&world);
    assert!(plays(&world, &stalker, 1000).await);
    assert_eq!(count_of(&world.portal, "action=handshake"), 1);
    assert_eq!(world.memory.tokens(), ["new 1"]);
}

/// The same after a session whose hour is over: the handshake's token is tried first, and the portal's no to the old
/// one does not end it.
#[tokio::test]
async fn a_begun_sign_in_outlives_the_session_before_it() {
    let (world, stalker) = world_with_two(2 * TOKEN_MS, |token, n| match (token, n) {
        ("begun", 0) => said(10, 502, ""),
        ("begun", _) => good_profile(),
        _ => said(10, 403, ""),
    });
    assert!(!plays(&world, &stalker, 1000).await);
    world.clock.pass(31_000).await;
    assert!(plays(&world, &stalker, 1000).await);
    assert_eq!(count_of(&world.portal, "action=handshake"), 0);
    assert_eq!(tokens_of(&world), ["begun", "old", "begun", "begun"]);
    assert_eq!(world.memory.tokens(), ["begun"]);
}

/// A world where "old" was signed in `age` ago and "begun" was answered after it but not finished, and a portal that
/// says of each profile call what `profile` does: which token, and how many calls came before.
fn world_with_two(
    age: u64,
    profile: impl Fn(&str, u64) -> Said + Send + Sync + 'static,
) -> (World, Stalker) {
    let asked = AtomicU64::new(0);
    let usual = portal_with(|_| said(10, 200, r#"{"js":{"cmd":"ffmpeg http://cdn.invalid/1"}}"#));
    let says: Says = Box::new(move |heard| {
        if heard.1.contains("action=get_profile") {
            return profile(&heard.2, asked.fetch_add(1, Ordering::SeqCst));
        }
        usual(heard)
    });
    let world = world(START, Some("old"), Knobs::default(), says);
    locked(&world.memory.session).as_mut().unwrap().at = START - age;
    let note = SignInNote {
        unfinished: Some(Unfinished {
            token: "begun".into(),
            random: "5".into(),
            until: START + UNFINISHED_MS / 2,
        }),
        ..SignInNote::default()
    };
    let device = profile_of(&Value::Null, 0).device();
    *locked(&world.memory.sign_in) = Some((device, note));
    let stalker = started_again(&world);
    (world, stalker)
}

/// The tokens the portal saw, one for each request; a handshake has none.
fn tokens_of(world: &World) -> Vec<String> {
    let heard = world.portal.heard().into_iter();
    heard.map(|heard| heard.2).collect()
}

fn good_profile() -> Said {
    said(10, 200, r#"{"js":{"id":7}}"#)
}

/// The older session is answered with a page three times and given up: not the begun one.
#[tokio::test]
async fn a_begun_sign_in_outlives_unclear_answers_to_the_older_one() {
    let (world, stalker) = world_with_two(2 * TOKEN_MS, |token, n| match (token, n) {
        ("begun", 0) => said(10, 502, ""),
        ("begun", _) => good_profile(),
        _ => said(10, 200, "<html>Maintenance</html>"),
    });
    for _ in 0..4 {
        assert!(!plays(&world, &stalker, 1000).await);
        world.clock.pass(125_000).await;
    }
    assert!(plays(&world, &stalker, 1000).await);
    let tokens = tokens_of(&world);
    assert_eq!(tokens, ["begun", "old", "old", "old", "begun", "begun"]);
    assert_eq!(count_of(&world.portal, "action=handshake"), 0);
}

/// The older session is renewed in its last minutes while the portal is away: the begun one is not forgotten for it.
#[tokio::test]
async fn a_begun_sign_in_outlives_a_renewal_that_failed() {
    let (world, stalker) =
        world_with_two(TOKEN_MS - NEAR_END_MS / 2, |token, n| match (token, n) {
            ("old", 0) => said(10, 502, ""),
            ("old", _) => said(10, 403, ""),
            _ => good_profile(),
        });
    let session = stalker.session().unwrap();
    let token = tokio::spawn(async move { session.token(false).await });
    world.clock.pass(1000).await;
    assert_eq!(token.await.unwrap().ok().as_deref(), Some("old"));
    world.clock.pass(NEAR_END_MS).await;
    assert!(plays(&world, &stalker, 1000).await);
    assert_eq!(tokens_of(&world), ["old", "old", "begun", "begun"]);
    assert_eq!(count_of(&world.portal, "action=handshake"), 0);
}

/// The begun one is refused: the older session, which nobody refused, is renewed before there is a handshake.
#[tokio::test]
async fn the_older_session_is_renewed_when_the_begun_one_is_refused() {
    let (world, stalker) = world_with_two(2 * TOKEN_MS, |token, _| match token {
        "old" => good_profile(),
        _ => said(10, 403, ""),
    });
    assert!(plays(&world, &stalker, 1000).await);
    assert_eq!(tokens_of(&world), ["begun", "old", "old"]);
    assert_eq!(count_of(&world.portal, "action=handshake"), 0);

    // The same when the begun one's time is over before anybody asks.
    let (world, stalker) = world_with_two(2 * TOKEN_MS, |_, _| good_profile());
    world.clock.pass(UNFINISHED_MS).await;
    assert!(plays(&world, &stalker, 1000).await);
    assert_eq!(tokens_of(&world), ["old", "old"]);

    // Both refused: one handshake, and neither is asked with again.
    let (world, stalker) = world_with_two(2 * TOKEN_MS, |token, _| match token {
        "begun" | "old" => said(10, 403, ""),
        _ => good_profile(),
    });
    assert!(plays(&world, &stalker, 1000).await);
    assert_eq!(world.portal.heard().len(), 5);
    assert_eq!(count_of(&world.portal, "action=get_profile"), 3);
    assert_eq!(count_of(&world.portal, "action=handshake"), 1);
    assert_eq!(world.memory.tokens(), ["new 1"]);
}

/// A clock that is set ahead ends no pause: neither the one after a refused sign-in nor the breaker's.
#[tokio::test]
async fn a_clock_set_ahead_ends_no_pause() {
    let says: Says = Box::new(|_| said(10, 403, ""));
    let knobs = Knobs {
        breaker_failures: 1,
        ..Knobs::default()
    };
    let world = world(START, None, knobs.clone(), says);
    world.stalker.switch(usual_profile());
    assert!(!plays(&world, &world.stalker, 1000).await);
    let waits = world.stalker.sign_in_waits();
    assert!(waits.is_some());
    world.clock.sleeps(2 * TOKEN_MS);
    assert_eq!(world.stalker.sign_in_waits(), waits);
    let session = world.stalker.session().unwrap();
    let is_open = session.state().breaker.is_open(session.now(), &knobs);
    assert!(is_open);
    assert!(!plays(&world, &world.stalker, 1000).await);
    assert_eq!(world.portal.heard().len(), 1);
    world.clock.pass(30_000).await;
    assert!(!plays(&world, &world.stalker, 1000).await);
    assert_eq!(world.portal.heard().len(), 2);
}

/// The portal gives no new token while the old one lives: the session goes on, and nothing says that the portal is away.
#[tokio::test]
async fn a_session_that_goes_on_is_no_failure() {
    let links = AtomicU64::new(0);
    let says: Says = Box::new(move |heard| {
        if heard.1.contains("action=handshake") {
            return said(10, 200, r#"{"js":{}}"#);
        }
        if heard.1.contains("action=get_profile") {
            return said(10, 200, r#"{"js":{"id":7}}"#);
        }
        match links.fetch_add(1, Ordering::SeqCst) {
            0 => said(10, 200, "Authorization failed."),
            _ => said(10, 200, r#"{"js":{"cmd":"ffmpeg http://cdn.invalid/1"}}"#),
        }
    });
    let knobs = Knobs {
        breaker_failures: 1,
        ..Knobs::default()
    };
    let world = world(START, Some("old"), knobs, says);
    world.stalker.switch(usual_profile());
    assert!(plays(&world, &world.stalker, 1000).await);
    assert_eq!(count_of(&world.portal, "action=handshake"), 1);
    // But no other handshake for a while.
    assert!(world.stalker.sign_in_waits().is_some());
}

/// The machine sleeps for two hours just after a sign-in: the token is renewed before anything is asked with it.
#[tokio::test]
async fn a_tokens_hour_goes_on_while_the_machine_sleeps() {
    let says = portal_with(|_| said(10, 200, r#"{"js":{"cmd":"ffmpeg http://cdn.invalid/1"}}"#));
    let world = world(START, None, Knobs::default(), says);
    world.stalker.switch(usual_profile());
    assert!(plays(&world, &world.stalker, 1000).await);
    let before = world.portal.heard().len();
    world.clock.sleeps(2 * TOKEN_MS);
    assert!(plays(&world, &world.stalker, 1000).await);
    let heard = world.portal.heard().split_off(before);
    assert!(heard[0].1.contains("action=get_profile"), "{heard:?}");
    assert_eq!(heard.len(), 2, "{heard:?}");
    assert_eq!(count_of(&world.portal, "action=handshake"), 1);
}

#[test]
fn only_a_jump_forward_is_sleep() {
    let mut slept = Slept::new(1000, START);
    // The clock on the wall is corrected a little, and set back.
    assert_eq!(slept.until(2000, START + 1000 + SLEPT_MS - 1), 0);
    assert_eq!(slept.until(3000, START - TOKEN_MS), 0);
    assert_eq!(slept.until(4000, START - TOKEN_MS + 1000), 0);
    assert_eq!(slept.until(5000, START + 2000), TOKEN_MS);
    assert_eq!(slept.until(6000, START + 3000), TOKEN_MS);
}

/// Node says at the start which profile there is, twice when it isn't sure: no brake is lifted by that.
/// An admin's action lifts it.
#[tokio::test]
async fn only_an_admin_lifts_the_brake() {
    let says: Says = Box::new(|_| said(10, 403, ""));
    let world = world(START, None, Knobs::default(), says);
    let stalker = started_again(&world);
    assert!(!plays(&world, &stalker, 100).await);
    assert_eq!(world.portal.heard().len(), 1);
    stalker.start(usual_profile());
    assert!(!plays(&world, &stalker, 100).await);
    let stalker = started_again(&world);
    assert!(!plays(&world, &stalker, 100).await);
    assert_eq!(world.portal.heard().len(), 1);
    stalker.switch(usual_profile());
    assert!(!plays(&world, &stalker, 100).await);
    assert_eq!(world.portal.heard().len(), 2);
}

/// The day the subscription ends comes with the session's renewal, and nothing is asked for it.
#[tokio::test]
async fn a_portal_says_when_the_subscription_ends() {
    let says: Says = Box::new(|heard| {
        let body = if heard.1.contains("action=handshake") {
            r#"{"js":{"token":"new"}}"#
        } else {
            r#"{"js":{"id":7,"expire_billing_date":"2027-03-01 00:00:00"}}"#
        };
        said(10, 200, body)
    });
    let world = world(START, None, Knobs::default(), says);
    world.stalker.switch(usual_profile());
    assert_eq!(world.stalker.standing(), Standing::default());
    let session = world.stalker.session().unwrap();
    let token = tokio::spawn(async move { session.token(false).await });
    world.clock.pass(1000).await;
    assert!(token.await.unwrap().is_ok());
    let want = Standing {
        ends: Some(Some(End::Day(20_878))),
        refused: None,
    };
    assert_eq!(world.stalker.standing(), want);
    assert_eq!(world.portal.heard().len(), 2);
}

/// What can't be noted does not begin: no handshake goes out.
#[tokio::test]
async fn no_sign_in_without_its_note() {
    let world = world(
        START,
        None,
        Knobs::default(),
        portal_with(|_| said(10, 200, r#"{"js":[]}"#)),
    );
    world.memory.is_full.store(true, Ordering::SeqCst);
    let stalker = started_again(&world);
    assert!(!plays(&world, &stalker, 100).await);
    assert!(world.portal.heard().is_empty());
}

/// As Node's addressAlone (test/stalker-sign-in.test.ts has the same).
#[test]
fn a_link_is_its_address_alone() {
    for (cmd, want) in [
        ("http://cdn.invalid/1.mkv?a=b c", None),
        (
            "ffmpeg http://cdn.invalid/1.mkv",
            Some("http://cdn.invalid/1.mkv"),
        ),
        (
            " ffrt3\thttps://cdn.invalid/1",
            Some("https://cdn.invalid/1"),
        ),
        ("Auto HTTP://cdn.invalid/1", Some("HTTP://cdn.invalid/1")),
        ("ffrt http://localhost/ch/71_", None),
        (
            "ffrt http://localhosts.invalid/1",
            Some("http://localhosts.invalid/1"),
        ),
        ("ffmpeg /media/1.mpg", None),
        ("/media/1.mpg", None),
        ("two words http://cdn.invalid/1", None),
        ("ffmpeg", None),
        ("", None),
    ] {
        assert_eq!(address_alone(cmd), want, "{cmd}");
    }
    let given = |json: &str| with_address(json.into()).to_string();
    assert_eq!(
        given(r#"{"js":{"id":1,"cmd":"ffmpeg http://a.invalid/\"é","n":[1]},"text":"x"}"#),
        r#"{"js":{"id":1,"cmd":"http://a.invalid/\"é","n":[1]},"text":"x"}"#
    );
    assert_eq!(
        given(r#"{"cmd":"ffrt http://a.invalid/"}"#),
        r#"{"cmd":"http://a.invalid/"}"#
    );
    for same in [
        r#"{"js":[]}"#,
        "null",
        r#""ffmpeg http://a""#,
        r#"{"js":{"cmd":5}}"#,
    ] {
        assert_eq!(given(same), same);
    }
}

/// Only names go in the log.
#[test]
fn an_answers_values_are_not_logged() {
    let answer = r#"{"js":{"random":"secret-r","not valid":1},"text":"secret-t"}"#;
    assert_eq!(fields_of(answer), "{js, text}");
    let js = member(answer, "js").unwrap();
    assert_eq!(fields_of(js), "{random, not?valid}");
    assert_eq!(fields_of("[]"), "a list of 0");
    assert_eq!(fields_of("null"), "null");
    assert_eq!(fields_of(r#""secret""#), "a plain value");
}

/// The end: the sign-in under way is waited for, and nothing new begins. While it is held neither.
#[tokio::test]
async fn at_the_end_a_sign_in_may_end() {
    let says = portal_with(|_| said(10, 200, r#"{"js":{"cmd":"ffmpeg http://cdn.invalid/1"}}"#));
    let world = world(START, None, Knobs::default(), says);
    let stalker = Arc::new(started_again(&world));
    stalker.hold();
    assert!(!plays(&world, &stalker, 100).await);
    assert!(world.portal.heard().is_empty());
    stalker.start(usual_profile());
    let session = stalker.session().unwrap();
    let link = tokio::spawn(async move { session.movie_link(film(5)).await });
    world.clock.pass(20).await;
    let stop = tokio::spawn({
        let stalker = stalker.clone();
        async move { stalker.stop(4000).await }
    });
    world.clock.pass(1000).await;
    assert!(
        stop.is_finished(),
        "it does not wait for longer than needed"
    );
    assert_eq!(link.await.unwrap().err(), Some(Trouble::Switched));
    assert_eq!(world.memory.tokens(), ["new 1"]);
    assert_eq!(count_of(&world.portal, "create_link"), 0);
    assert!(!plays(&world, &stalker, 100).await);
    assert_eq!(world.portal.heard().len(), 2);
}

/// Its headers are Node's, in their order and spelling (rust/tests/cases/provider-wire.json).
#[test]
fn the_headers_are_nodes() {
    let file = portalcast_base::testing::cases().join("provider-wire.json");
    let wire: Value = serde_json::from_str(&std::fs::read_to_string(file).unwrap()).unwrap();
    let says = portal_with(|_| said(0, 200, ""));
    let world = world(START, None, Knobs::default(), says);
    let device = json!({ "port": 8080, "serialNumber": "SN 7" });
    world.stalker.switch(Some(profile_of(&device, 0)));
    let headers = world.stalker.session().unwrap().headers("a session");
    let node = wire[0]["asked"][0]["headers"].as_array().unwrap().iter();
    let node = node.map(|h| (h[0].as_str().unwrap(), h[1].as_str().unwrap()));
    // The wire fills in the host.
    let node = node.map(|(name, value)| (name, if name == "Host" { "" } else { value }));
    let headers = headers.iter().map(|(name, value)| (*name, value.as_str()));
    assert_eq!(headers.collect::<Vec<_>>(), node.collect::<Vec<_>>());
}

#[tokio::test]
async fn the_door_is_answered_as_node_answers_it() {
    use crate::provider_door::Answer;
    let says = portal_with(|heard| match heard.1.contains("create_link") {
        true => said(10, 500, ""),
        false => said(10, 200, r#"{"js":{"data":[{"id":5}],"n":1.50}}"#),
    });
    let world = world(START, Some("old"), Knobs::default(), says);
    let ask = async |op: Op, args: Value| {
        let stalker = world.stalker.clone();
        let asked = tokio::spawn(async move { stalker.ask_provider(op, args).await });
        world.clock.pass(100).await;
        match asked.await.unwrap() {
            Answer::Ok(given) => format!("{} {:?}", given.json, given.slot),
            Answer::Down => "down".into(),
            Answer::Failed(status) => format!("failed {status:?}"),
        }
    };
    let list = json!({ "category": "*", "page": 1 });
    // No profile, no portal.
    assert_eq!(ask(Op::Movies, list.clone()).await, "failed None");
    world.stalker.switch(other_profile());
    let want = r#"{"js":{"data":[{"id":281474976710661}],"n":1.5}} Some(1)"#;
    assert_eq!(ask(Op::Movies, list).await, want);
    let link = json!({ "id": "5", "series": "0" });
    for _ in 0..5 {
        assert_eq!(ask(Op::MovieLink, link.clone()).await, "failed None");
    }
    assert_eq!(ask(Op::SeriesLink, link).await, "down");
    assert_eq!(ask(Op::Expiry, json!({})).await, "null Some(1)");
    assert_eq!(ask(Op::TmdbSeason, json!({})).await, "failed None");
}
