//! Replays rust/tests/cases/provider-xtream.json as provider_stalker_tests.rs does its own (the clock and
//! the run of the steps are from there): every request at its millisecond, every answer, the counts and
//! the pace. Then what Rust does otherwise than Node, on purpose.

use super::*;
use crate::provider_json::read_body;
use crate::provider_pace::{Knobs, Later};
use crate::provider_stalker::tests::{
    Ends, TestClock, TestMemory, broken_of, compare, profile_of, run_steps, settle, wanted, way_of,
};
use crate::provider_wire::{Broken, PACKED_AS_BR, Reply, TOO_SLOW};
use serde_json::json;

const START: u64 = 1_800_000_000_000;

fn recorded() -> Value {
    let file = portalcast_base::testing::cases().join("provider-xtream.json");
    serde_json::from_str(&std::fs::read_to_string(file).unwrap()).unwrap()
}

type Said = (u64, Result<Reply, Broken>);
type Says = Box<dyn Fn(u64, &str) -> Said + Send + Sync>;

/// The provider: what it was asked, when, and what it says.
struct TestProvider {
    clock: Arc<TestClock>,
    began: u64,
    heard: Mutex<Vec<(u64, String)>>,
    says: Says,
}

impl Wire for TestProvider {
    fn send(&self, ask: WireAsk) -> Later<Result<Reply, Broken>> {
        let at = self.clock.now() - self.began;
        // Whatever happens: no stream is opened, for that may be the only one the account has.
        let path = ask
            .url
            .split_once("://")
            .unwrap()
            .1
            .split_once('/')
            .unwrap()
            .1;
        assert!(path.starts_with("player_api.php?"), "{}", ask.url);
        locked(&self.heard).push((at, ask.url.clone()));
        let (after, what) = (self.says)(at, &ask.url);
        let in_time = after < ask.timeout_ms;
        let wait = self.clock.sleep(after.min(ask.timeout_ms));
        Box::pin(async move {
            wait.await;
            if in_time { what } else { Err(TOO_SLOW) }
        })
    }
}

fn reply(status: u16, body: &str, retry_after: Option<&str>) -> Result<Reply, Broken> {
    Ok(Reply {
        status,
        retry_after: retry_after.map(String::from),
        data: read_body(body.into()).unwrap(),
    })
}

struct World {
    clock: Arc<TestClock>,
    provider: Arc<TestProvider>,
    xtream: Arc<Xtream>,
}

fn world(began: u64, says: Says) -> World {
    let clock = TestClock::at(began);
    let provider = Arc::new(TestProvider {
        clock: clock.clone(),
        began,
        heard: Mutex::default(),
        says,
    });
    let knobs: KnobsNow = Arc::new(Knobs::default);
    let xtream = Xtream::new(
        provider.clone(),
        clock.clone(),
        Arc::new(TestMemory::default()),
        knobs,
    );
    World {
        clock,
        provider,
        xtream: Arc::new(xtream),
    }
}

/// An Xtream profile; the usual one is at tv.invalid.
fn xtream_profile(changes: &Value, slot: u64) -> Option<Profile> {
    let mut profile = profile_of(changes, slot);
    profile.kind = Kind::Xtream;
    if changes.get("hostname").is_none() {
        profile.hostname = "tv.invalid".into();
    }
    Some(profile)
}

/// One step, answered as the recording writes it.
async fn answer(account: Arc<Account>, op: String, args: Value, way: Way) -> Value {
    let text = |name: &str| args.get(name).and_then(Value::as_str).unwrap_or_default();
    let got: Got = match op.as_str() {
        "channel_groups" => account.channel_groups(way).await,
        "channels" => account.channels(way).await,
        "movie_groups" => account.movie_groups(way).await,
        "series_groups" => account.series_groups(way).await,
        "channel_link" => Ok(account.channel_link(text("cmd"))),
        "vod_link" => Ok(account.command_link(text("cmd"))),
        "epg" => account.guide(text("id"), way).await,
        "movies" => account.movies(TitleAsk::from_args(&args), way).await,
        "series" => account.series(TitleAsk::from_args(&args), way).await,
        "movie_link" => account.movie_link(LinkAsk::from_args(&args)).await,
        "series_link" => account.series_link(LinkAsk::from_args(&args)).await,
        "token" => account.token().await,
        "clear" => {
            account.forget();
            return json!({ "ok": "null" });
        }
        "idle" => {
            let is_idle = account.is_idle(args["ms"].as_u64().unwrap());
            return json!({ "ok": is_idle.to_string() });
        }
        other => panic!("{other}"),
    };
    match got {
        Ok(given) => json!({ "ok": &*given.json }),
        Err(trouble) if trouble.is_down() => json!({ "down": true }),
        Err(trouble) => json!({ "failed": trouble.status() }),
    }
}

#[tokio::test]
async fn a_provider_is_asked_as_node_asks_it() {
    let all = recorded();
    let texts = all["texts"].as_array().unwrap();
    let sequences = all["sequences"].as_array().unwrap();
    assert_eq!(sequences.len(), 310);
    // Every sequence that differs, not the first alone.
    let (mut lines, mut failed) = (Vec::new(), 0);
    for sequence in sequences {
        let differ = replay(sequence, texts).await;
        failed += usize::from(!differ.is_empty());
        let name = sequence["name"].as_str().unwrap();
        for what in differ {
            let line: String = format!("{name}: {what}").chars().take(600).collect();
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

/// What is otherwise than recorded.
async fn replay(sequence: &Value, texts: &[Value]) -> Vec<String> {
    let mut differ = Vec::new();
    let began = sequence["begun"].as_u64().unwrap();
    let text_of = |at: &Value| texts[at.as_u64().unwrap() as usize].as_str().unwrap();
    let asks = wanted(sequence, "asks")
        .as_array()
        .unwrap()
        .iter()
        .map(|ask| {
            let what = match ask["fail"].as_str() {
                Some(code) => Err(broken_of(code)),
                None => reply(
                    ask["status"].as_u64().unwrap_or(200) as u16,
                    text_of(&ask["body"]),
                    ask["retry"].as_str(),
                ),
            };
            let heard = (ask["at"].as_u64().unwrap(), text_of(&ask["to"]).to_string());
            (heard, (ask["after"].as_u64().unwrap(), what))
        });
    let asks: Vec<((u64, String), Said)> = asks.collect();
    let left = Arc::new(Mutex::new(asks));
    let not_asked: Arc<Mutex<Vec<String>>> = Arc::default();
    let (its_left, its_not_asked) = (left.clone(), not_asked.clone());
    let world = world(
        began,
        Box::new(move |at, url| {
            let mut left = locked(&its_left);
            match left.iter().position(|(ask, _)| ask.0 == at && ask.1 == url) {
                Some(found) => left.remove(found).1,
                None => {
                    locked(&its_not_asked).push(format!("not to be asked: {at} {url}"));
                    (0, Err(Broken::new("NOT_RECORDED", false, false)))
                }
            }
        }),
    );
    let slot = sequence["slot"].as_u64().unwrap_or(0);
    world
        .xtream
        .switch(xtream_profile(&sequence["profile"], slot));
    let steps = sequence["steps"].as_array().unwrap();
    let start = |i: usize, step: &Value, ends: &Ends| {
        let op = step["op"].as_str().unwrap().to_string();
        let (args, way) = (step["args"].clone(), way_of(step));
        let account = world.xtream.account().unwrap();
        let (clock, ends) = (world.clock.clone(), ends.clone());
        tokio::spawn(async move {
            let mut end = answer(account, op, args, way).await;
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
    let told = world.xtream.counts().take().unwrap_or_default();
    let mut outcomes: Vec<String> = told["portal"]
        .as_array()
        .into_iter()
        .flatten()
        .map(|o| json!([o["category"], o["ok"], o["status"], o["n"]]).to_string())
        .collect();
    outcomes.sort();
    let metrics = wanted(sequence, "metrics").as_array().unwrap().iter();
    let mut metrics: Vec<String> = metrics.map(Value::to_string).collect();
    metrics.sort();
    compare(&mut differ, "metrics", outcomes, metrics);
    let outbound = told.get("counts").cloned().unwrap_or(json!({}));
    compare(
        &mut differ,
        "outbound",
        &outbound,
        wanted(sequence, "outbound"),
    );
    compare(
        &mut differ,
        "pace",
        &json!(world.xtream.pace()),
        &sequence["pace"],
    );
    differ
}

/// The request as Node's client writes it on a socket, but for the codings, and the connection's own.
#[tokio::test]
async fn a_request_looks_as_nodes() {
    struct Seen(Mutex<Vec<WireAsk>>);
    impl Wire for Seen {
        fn send(&self, ask: WireAsk) -> Later<Result<Reply, Broken>> {
            locked(&self.0).push(ask);
            Box::pin(async { reply(200, "[]", None) })
        }
    }
    let seen = Arc::new(Seen(Mutex::default()));
    let xtream = Xtream::new(
        seen.clone(),
        TestClock::at(START),
        Arc::new(TestMemory::default()),
        Arc::new(Knobs::default),
    );
    let place = json!({ "hostname": "127.0.0.1", "port": "8080" });
    xtream.switch(xtream_profile(&place, 0));
    let account = xtream.account().unwrap();
    assert!(account.guide("71", Way::Person).await.is_ok());
    let asked = locked(&seen.0).remove(0);
    let wire = &recorded()["wire"];
    let line = wire["line"].as_str().unwrap();
    let target = line.split(' ').nth(1).unwrap();
    assert_eq!(asked.url, format!("http://127.0.0.1:8080{target}"));
    let node = wire["headers"].as_array().unwrap().iter();
    let node = node.map(|h| (h[0].as_str().unwrap(), h[1].as_str().unwrap()));
    // In their order and spelling; the wire fills in the host.
    let node = node.map(|(name, value)| (name, if name == "Host" { "" } else { value }));
    let headers = asked.headers.iter();
    let headers = headers.map(|(name, value)| (*name, value.as_str()));
    assert_eq!(headers.collect::<Vec<_>>(), node.collect::<Vec<_>>());
}

/// A provider that packs as `br` is asked once more without it, and not offered it any more.
#[tokio::test]
async fn br_is_offered_until_a_provider_takes_it() {
    struct PacksAsBr(Mutex<Vec<bool>>);
    impl Wire for PacksAsBr {
        fn send(&self, ask: WireAsk) -> Later<Result<Reply, Broken>> {
            let codings = ask.headers.iter().find(|(n, _)| *n == "Accept-Encoding");
            let is_offered = codings.unwrap().1.ends_with(", br");
            locked(&self.0).push(is_offered);
            Box::pin(async move {
                if is_offered {
                    return Err(PACKED_AS_BR.in_answer(200));
                }
                reply(200, "[]", None)
            })
        }
    }
    let wire = Arc::new(PacksAsBr(Mutex::default()));
    let xtream = Xtream::new(
        wire.clone(),
        TestClock::at(START),
        Arc::new(TestMemory::default()),
        Arc::new(Knobs::default),
    );
    xtream.switch(xtream_profile(&Value::Null, 0));
    let account = xtream.account().unwrap();
    for channel in ["71", "72"] {
        assert!(account.guide(channel, Way::Person).await.is_ok());
    }
    assert_eq!(*locked(&wire.0), [true, false, false]);
}

fn heard(world: &World) -> Vec<(u64, String)> {
    locked(&world.provider.heard).clone()
}

/// Two requests of the background wait, one is under way: the old provider gets no more.
#[tokio::test]
async fn after_a_switch_the_old_provider_hears_nothing_more() {
    let world = world(
        START,
        Box::new(|_, _| (1000, reply(200, r#"[{"category_id":"5"}]"#, None))),
    );
    world.xtream.switch(xtream_profile(&Value::Null, 0));
    let account = world.xtream.account().unwrap();
    let first = tokio::spawn({
        let account = account.clone();
        async move { account.channel_groups(Way::Person).await }
    });
    let guides: Vec<_> = ["1", "2"]
        .map(|id| {
            let account = account.clone();
            tokio::spawn(async move { account.guide(id, Way::Background).await })
        })
        .into();
    world.clock.pass(500).await;
    assert_eq!(heard(&world).len(), 2);
    let other = json!({ "hostname": "other.invalid" });
    world.xtream.switch(xtream_profile(&other, 1));
    world.clock.pass(60_000).await;
    // What was under way is answered, as the old profile's.
    let first = first.await.unwrap().ok().unwrap();
    assert_eq!(first.slot, 0);
    let mut ends = Vec::new();
    for guide in guides {
        ends.push(guide.await.unwrap().err());
    }
    // Not an empty guide: that would be stored as the channel's.
    assert_eq!(ends, [None, Some(Trouble::Switched)]);
    assert_eq!(heard(&world).len(), 2);
    let account = world.xtream.account().unwrap();
    let list = tokio::spawn(async move { account.channel_groups(Way::Person).await });
    world.clock.pass(2000).await;
    assert_eq!(list.await.unwrap().ok().unwrap().slot, 1);
    let asked = heard(&world);
    assert_eq!(asked.len(), 3);
    assert!(asked[2].1.starts_with("http://other.invalid:80/"));
}

/// An account that has ended refuses every question, a list or a title alike: after two the provider is
/// left alone, ever longer. One question refused again and again says nothing about the others.
#[tokio::test]
async fn a_refused_account_is_not_asked_for_everything() {
    const ENDED: &str = r#"{"user_info":{"auth":0}}"#;
    for (status, body) in [(200, ENDED), (403, "")] {
        let world = world(START, Box::new(move |_, _| (10, reply(status, body, None))));
        world.xtream.switch(xtream_profile(&Value::Null, 0));
        let ask = |channel: u64| {
            let account = world.xtream.account().unwrap();
            tokio::spawn(async move { account.guide(&channel.to_string(), Way::Person).await })
        };
        for _ in 0..3 {
            let one = ask(1);
            world.clock.pass(100).await;
            assert!(one.await.unwrap().is_err());
        }
        assert_eq!(heard(&world).len(), 3);
        // A guide refresh: a channel each second for half an hour.
        for second in 0..1800 {
            let one = ask(2 + second);
            world.clock.pass(1000).await;
            assert!(one.await.unwrap().is_err(), "no empty guide");
        }
        let asked = heard(&world).len();
        assert!(asked <= 3 + 7, "{asked} requests");
        // An admin has saved the profile again: the next one goes out.
        world.xtream.switch(xtream_profile(&Value::Null, 0));
        let one = ask(5000);
        world.clock.pass(100).await;
        assert!(one.await.unwrap().is_err());
        assert_eq!(heard(&world).len(), asked + 1);
    }
}

/// A forbidden title among others is refused for itself.
#[tokio::test]
async fn one_forbidden_title_stops_no_other() {
    let says: Says =
        Box::new(
            |_, url| match url.contains("vod_id=5&") || url.ends_with("vod_id=5") {
                true => (10, reply(403, "", None)),
                false => (10, reply(200, r#"{"info":{"name":"A"}}"#, None)),
            },
        );
    let world = world(START, says);
    world.xtream.switch(xtream_profile(&Value::Null, 0));
    for (id, is_ok) in [(5, false), (6, true), (5, false), (7, true), (8, true)] {
        let account = world.xtream.account().unwrap();
        let ask = TitleAsk::from_args(&json!({ "movieId": id }));
        let film = tokio::spawn(async move { account.movies(ask, Way::Person).await });
        world.clock.pass(100).await;
        assert_eq!(film.await.unwrap().is_ok(), is_ok, "{id}");
    }
    assert_eq!(heard(&world).len(), 5);
}

#[tokio::test]
async fn an_answer_past_its_time_is_let_go() {
    let says: Says = Box::new(|_, _| (10, reply(200, r#"{"info":{"name":"A"}}"#, None)));
    let world = world(START, says);
    world.xtream.switch(xtream_profile(&Value::Null, 0));
    let account = world.xtream.account().unwrap();
    for id in [5, 6] {
        let asking = account.clone();
        let ask = TitleAsk::from_args(&json!({ "movieId": id }));
        let film = tokio::spawn(async move { asking.movies(ask, Way::Person).await });
        world.clock.pass(100).await;
        assert!(film.await.unwrap().is_ok(), "{id}");
        assert_eq!(account.state().kept.len(), 1, "{id}");
        world.clock.skip(KEPT_MS);
    }
}

#[test]
fn a_title_with_an_escaped_slash_is_read() {
    let title = r#""TmV3cyAmIFdlYXRoZXI\/""#;
    assert_eq!(title_of(Some(title)), r#""News & Weather?""#);
}

/// The background's request waits in a paused line; a person asks at once, and the background has that
/// answer when its turn comes.
#[tokio::test]
async fn the_background_gets_what_a_person_asked_for() {
    let says: Says = Box::new(|at, _| match at {
        0 => (10, reply(429, "", None)),
        _ => (10, reply(200, "[]", None)),
    });
    let world = world(START, says);
    world.xtream.switch(xtream_profile(&Value::Null, 0));
    let ask = |way: Way| {
        let account = world.xtream.account().unwrap();
        tokio::spawn(async move { account.channel_groups(way).await })
    };
    let background = ask(Way::Background);
    world.clock.pass(1000).await;
    let person = ask(Way::Person);
    world.clock.pass(100).await;
    assert!(person.await.unwrap().is_ok());
    world.clock.pass(100_000).await;
    assert!(background.await.unwrap().is_ok());
    assert_eq!(heard(&world).len(), 2);
}

/// An edit that leaves the account as it is forgets the lists, and ends nothing that is under way.
#[tokio::test]
async fn an_edit_of_the_same_account_ends_nothing() {
    let world = world(
        START,
        Box::new(|_, _| (1000, reply(200, r#"[{"category_id":"5"}]"#, None))),
    );
    world.xtream.switch(xtream_profile(&Value::Null, 0));
    let account = world.xtream.account().unwrap();
    let groups = tokio::spawn(async move { account.channel_groups(Way::Person).await });
    world.clock.pass(500).await;
    world.xtream.switch(xtream_profile(&Value::Null, 2));
    let account = world.xtream.account().unwrap();
    let after = tokio::spawn(async move { account.channel_groups(Way::Person).await });
    world.clock.pass(1000).await;
    // With the ids of the profile it was asked for.
    assert_eq!(groups.await.unwrap().ok().unwrap().slot, 0);
    assert_eq!(after.await.unwrap().ok().unwrap().slot, 2);
    assert_eq!(heard(&world).len(), 1);
}

#[tokio::test]
async fn the_end_is_a_time_or_the_providers_own_words() {
    for (body, want) in [
        (
            r#"{"user_info":{"exp_date":"1830000000"}}"#,
            Expiry::At(1.83e12),
        ),
        (
            r#"{"user_info":{"exp_date":1830000000}}"#,
            Expiry::At(1.83e12),
        ),
        (
            r#"{"user_info":{"exp_date":null}}"#,
            Expiry::Text("null".into()),
        ),
        (
            r#"{"user_info":{"exp_date":"never"}}"#,
            Expiry::Text("\"never\"".into()),
        ),
        (r#"{}"#, Expiry::Text("null".into())),
    ] {
        let world = world(START, Box::new(move |_, _| (0, reply(200, body, None))));
        world.xtream.switch(xtream_profile(&Value::Null, 0));
        let account = world.xtream.account().unwrap();
        let end = tokio::spawn(async move { account.expiry().await });
        settle().await;
        world.clock.pass(10).await;
        assert_eq!(end.await.unwrap(), Ok(want), "{body}");
    }
}

#[tokio::test]
async fn the_account_page_says_how_the_account_stands() {
    let at = Some(End::At(1_830_000_000_000));
    for (body, ends, refused) in [
        (
            r#"{"user_info":{"auth":1,"status":"Active","exp_date":"1830000000"}}"#,
            Some(at),
            None,
        ),
        (
            r#"{"user_info":{"auth":1,"status":"Banned","exp_date":null}}"#,
            Some(None),
            Some("blocked"),
        ),
        (r#"{"user_info":{"auth":0}}"#, None, None),
    ] {
        let world = world(START, Box::new(move |_, _| (0, reply(200, body, None))));
        world.xtream.switch(xtream_profile(&Value::Null, 0));
        assert_eq!(world.xtream.standing(), Standing::default());
        let account = world.xtream.account().unwrap();
        let asked = tokio::spawn(async move { account.expiry().await });
        settle().await;
        world.clock.pass(10).await;
        let _ = asked.await.unwrap();
        let want = Standing { ends, refused };
        assert_eq!(world.xtream.standing(), want, "{body}");
    }
}

/// The door leaves the subscription's end to Node, without a request.
#[tokio::test]
async fn the_door_does_not_ask_for_the_end() {
    let world = world(START, Box::new(|_, _| (0, reply(200, "{}", None))));
    world.xtream.switch(xtream_profile(&Value::Null, 0));
    for op in [Op::Expiry, Op::TmdbSeason] {
        let answer = world.xtream.ask_provider(op, json!({})).await;
        assert!(matches!(answer, provider_door::Answer::Failed(None)));
    }
    assert!(heard(&world).is_empty());
}

#[test]
fn orders_that_node_has_no_sure_answer_for() {
    let order = |json: &str, sort: &str| {
        let rows = picked(Titles::Movies, json, None, Some(sort.into())).unwrap();
        let ids = rows.iter().map(|at| {
            let id = maybe(Some(&json[at.clone()]), "stream_id");
            id.unwrap().to_string()
        });
        ids.collect::<Vec<_>>().join(" ")
    };
    // A time that is no number comes last, whichever way.
    let json = r#"[{"stream_id":1,"added":"soon"},{"stream_id":2,"added":"5"},{"stream_id":3,"added":"9"},{"stream_id":4}]"#;
    assert_eq!(order(json, "added"), "3 2 4 1");
    assert_eq!(order(json, "oldest"), "4 2 3 1");
    // A character without a known place is passed over.
    let odd = '\u{10fffd}';
    assert!(sort_key(&odd.to_string()).is_none());
    let json = format!(
        r#"[{{"stream_id":1,"name":"c"}},{{"stream_id":2,"name":"{odd}b"}},{{"stream_id":3,"name":"a"}}]"#
    );
    assert_eq!(order(&json, "name"), "3 2 1");
}
