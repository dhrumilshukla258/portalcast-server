//! Replays rust/tests/cases/provider-stalker.json: every request at its millisecond, every answer, the
//! counts and the pace afterwards. The clock is the test's own, so half an hour takes no time, and the
//! portal is in this process. Then what Rust does otherwise than Node, on purpose.

use super::*;
use crate::provider_json::{quoted, read_body};
use crate::provider_pace::Later;
use crate::provider_wire::{Broken, CUT, Reply, TOO_SLOW};
use serde_json::json;
use std::collections::BTreeMap;
use std::sync::atomic::AtomicU64;
use tokio::sync::oneshot;

/// More turns than any chain of wake-ups here needs.
const TURNS: usize = 200;
const START: u64 = 1_800_000_000_000;

/// All that can go on without the clock does.
async fn settle() {
    for _ in 0..TURNS {
        tokio::task::yield_now().await;
    }
}

struct TestClock {
    now: AtomicU64,
    number: AtomicU64,
    sleepers: Mutex<BTreeMap<(u64, u64), oneshot::Sender<()>>>,
}

impl TestClock {
    fn at(now: u64) -> Arc<TestClock> {
        Arc::new(TestClock {
            now: AtomicU64::new(now),
            number: AtomicU64::new(0),
            sleepers: Mutex::default(),
        })
    }

    fn next(&self) -> Option<u64> {
        let sleepers = locked(&self.sleepers);
        sleepers.keys().next().map(|(at, _)| *at)
    }

    /// Goes to `at` and wakes who is due, in the order they went to sleep for.
    fn go_to(&self, at: u64) {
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

    /// Lets `ms` pass, one wake-up after the other.
    async fn pass(&self, ms: u64) {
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

#[derive(Default)]
struct TestTokens(Mutex<Vec<String>>);

impl Tokens for TestTokens {
    fn stored(&self) -> Option<String> {
        locked(&self.0).first().cloned()
    }

    fn keep(&self, token: &str) {
        *locked(&self.0) = vec![token.to_string()];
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
        data: read_body(body.as_bytes()).unwrap(),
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
    handshakes: usize,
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
            self.handshakes += 1;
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
        let token = ask
            .headers
            .iter()
            .find(|(n, _)| *n == header::AUTHORIZATION);
        let token = token.unwrap().1.as_str();
        // As the recording: without a token the word itself is left.
        let token = token.strip_prefix("Bearer ").unwrap_or(token);
        let heard = (now - self.began, with_time_named(url, now), token.into());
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

fn broken_of(code: &str) -> Broken {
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

fn profile_of(changes: &Value, slot: u64) -> Profile {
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
    tokens: Arc<TestTokens>,
    stalker: Arc<Stalker>,
}

impl World {
    /// Takes the profile; from here on only its portal may be asked.
    fn goes_to(&self, profile: Profile) {
        let portal = profile.base_url();
        let portal = portal.strip_prefix("http://").unwrap();
        locked(&self.portal.rules).active = format!("{portal}/");
        self.stalker.switch(Some(profile));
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
    let tokens = Arc::new(TestTokens(Mutex::new(
        row.iter().map(|row| row.to_string()).collect(),
    )));
    let stalker = Stalker::new(
        portal.clone(),
        clock.clone(),
        tokens.clone(),
        Arc::new(move || knobs.clone()),
    );
    World {
        clock,
        portal,
        tokens,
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
    let file = std::path::Path::new(env!("CARGO_MANIFEST_DIR"))
        .join("rust/tests/cases/provider-stalker.json");
    let all: Value = serde_json::from_str(&std::fs::read_to_string(file).unwrap()).unwrap();
    let texts = all["texts"].as_array().unwrap();
    let sequences = all["sequences"].as_array().unwrap();
    assert_eq!(sequences.len(), 294);
    // Every sequence that differs, not the first alone.
    let (mut lines, mut failed) = (Vec::new(), 0);
    for sequence in sequences {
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
fn compare<T: PartialEq + std::fmt::Debug>(differ: &mut Vec<String>, what: &str, got: T, node: T) {
    if got != node {
        differ.push(format!("{what}: {got:?}, wanted {node:?}"));
    }
}

/// What is otherwise than in Node.
async fn replay(sequence: &Value, texts: &[Value]) -> Vec<String> {
    let mut differ = Vec::new();
    let began = sequence["begun"].as_u64().unwrap();
    let text_of = |at: &Value| texts[at.as_u64().unwrap() as usize].as_str().unwrap();
    // As in Node, but where Rust does better on purpose (`rust` says why).
    let better = &sequence["rust"];
    let wanted = |what: &str| better.get(what).unwrap_or(&sequence[what]);
    // What is asked, and told; each once.
    let asks = wanted("asks").as_array().unwrap().iter().map(|ask| {
        let what = match ask["fail"].as_str() {
            Some(code) => Err(broken_of(code)),
            None => Ok(Reply {
                status: ask["status"].as_u64().unwrap_or(200) as u16,
                retry_after: ask["retry"].as_str().map(String::from),
                data: read_body(text_of(&ask["body"]).as_bytes()).unwrap(),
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
    world.goes_to(profile_of(&sequence["profile"], slot));

    let steps = sequence["steps"].as_array().unwrap();
    let ends = Arc::new(Mutex::new(vec![Value::Null; steps.len()]));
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
        let next = [step, world.clock.next()].into_iter().flatten().min();
        let Some(next) = next else {
            differ.push("a step has no end".into());
            break;
        };
        world.clock.go_to(next);
        settle().await;
        while let Some((_, i)) = waiting.next_if(|(at, _)| *at <= world.clock.now()) {
            let step = &steps[i];
            let op = step["op"].as_str().unwrap().to_string();
            let args = step["args"].clone();
            if op == "switch" {
                let slot = args["slot"].as_u64().unwrap();
                let next = profile_of(&args["profile"], slot);
                world.goes_to(next);
                let at = world.clock.now() - began;
                locked(&ends)[i] = json!({ "at": at, "ok": "null" });
                continue;
            }
            let way = match step["bg"] == true {
                true => Way::Background,
                false => Way::Person,
            };
            let session = world.stalker.session().unwrap();
            let (clock, ends) = (world.clock.clone(), ends.clone());
            tokio::spawn(async move {
                let mut end = answer(session, op, args, way).await;
                end["at"] = (clock.now() - began).into();
                locked(&ends)[i] = end;
            });
        }
    }
    let ends = locked(&ends).clone();
    for (i, want) in wanted("ends").as_array().unwrap().iter().enumerate() {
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
    let row = json!(locked(&world.tokens.0).clone());
    let what = "the stored token";
    compare(&mut differ, what, &row, wanted("row_after"));
    compare_counts(&mut differ, &wanted, &world);
    // Whatever is recorded for Rust: never more sessions than Node, and the rules.
    let of_node = sequence["asks"].as_array().unwrap().iter();
    let of_node = of_node.filter(|ask| text_of(&ask["to"]).contains("action=handshake"));
    let of_node = of_node.count();
    let mut rules = locked(&world.portal.rules);
    if rules.handshakes > of_node {
        let handshakes = rules.handshakes;
        differ.push(format!("{handshakes} handshakes, Node {of_node}"));
    }
    differ.append(&mut rules.broken);
    drop(rules);
    differ
}

fn compare_counts<'a>(
    differ: &mut Vec<String>,
    wanted: &impl Fn(&str) -> &'a Value,
    world: &World,
) {
    let told = world.stalker.counts().take().unwrap_or_default();
    let none = Vec::new();
    let list = |what: &str| told[what].as_array().unwrap_or(&none).clone();
    let mut outcomes: Vec<String> = list("portal")
        .iter()
        .map(|o| json!([o["category"], o["ok"], o["status"], o["n"]]).to_string())
        .collect();
    outcomes.sort();
    let want = wanted("metrics").as_array().unwrap().iter();
    let mut want: Vec<String> = want.map(Value::to_string).collect();
    want.sort();
    compare(differ, "metrics", outcomes, want);
    let outbound = told.get("counts").cloned().unwrap_or(json!({}));
    compare(differ, "outbound", &outbound, wanted("outbound"));
    let mut links: BTreeMap<String, (u64, u64)> = BTreeMap::new();
    for link in list("links") {
        let kind = link["kind"].as_str().unwrap().to_string();
        let (all, failed) = links.entry(kind).or_default();
        *all += 1;
        *failed += u64::from(link["ok"] == false);
    }
    compare(differ, "links", &json!(links), wanted("links"));
    let mut pace = world.stalker.pace();
    pace.sort_unstable();
    let want = wanted("pace").as_array().unwrap().iter();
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
    assert_eq!(locked(&world.tokens.0).clone(), ["old"]);
    let session = world.stalker.session().unwrap();
    let list = tokio::spawn(async move { session.movies(page("1"), Way::Person).await });
    world.clock.pass(1000).await;
    let list = list.await.unwrap().ok().unwrap();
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
    world.clock.pass(1000).await;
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
    assert!(locked(&world.tokens.0).is_empty());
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
    let want: Vec<u32> = (1..40).chain([0]).collect();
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
