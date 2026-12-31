//! The client of an Xtream provider (src/providers/xtream-client.ts), with the ids of the profile
//! (profileIds.ts) and the pace (portalPace.ts). It answers in a Stalker portal's shape.
//! rust/tests/cases/provider-xtream.json records what Node asks a provider and what it makes of the
//! answers.
//!
//! What must stay true:
//! - There is no session: every request carries the account. Nothing is tried again, but for a 429 of the
//!   background, which its queue waits out.
//! - **No stream is ever opened.** An account often allows one, and whoever probes a link takes it from the
//!   viewer. Every request goes to `player_api.php`; a link is put together from the account and an id.
//! - A provider that refuses the account (401, 403, `auth: 0`) is left alone for a while, ever longer
//!   (provider_brake.rs): after two different refused questions with no answer between.
//! - The provider gives its lists whole. A list is kept once, as the text it came in; a page reads its own
//!   14 entries. Which entries a search or an order leaves is kept for ten seconds: pages are asked for
//!   one after the other.
//! - **An address holds the account's user name and password.** Answers do, so `Given` has no Debug and
//!   nothing of them goes in a log.
//! - After `switch` nothing more goes to the old provider, and nothing of it is kept as the new one's.
//!
//! Otherwise than Node:
//! - Only a proper answer closes the breaker. A person does not wait for what the background asks, and who
//!   waited for a turn is not sent when the breaker opened meanwhile.
//! - The subscription's end is not answered at the door: Node writes the day in the server's own zone
//!   and language (`toLocaleString`). `expiry` gives what the provider says.
//! - A title whose time is no number comes last in an order by time; where Node's sort puts it depends on
//!   its neighbours.
//! - A name with a character that channel_order.rs doesn't know sorts as if it had it not.
//! - A guide entry whose time has another form than the usual ones and no zone has no time ("NaN"); Node
//!   reads it in the server's zone.

#![allow(dead_code)] // wired by the lead

use crate::channel_order::sort_key;
use crate::provider_brake::{Brake, Failure};
use crate::provider_counts::Counts;
use crate::provider_door::{self, Op, ProviderDoor};
use crate::provider_ids::{portal_id, scoped_answer};
use crate::provider_json::{entries, is_list, member, quoted};
use crate::provider_pace::{Breaker, Clock, KnobsNow, Paces, Pauses, Way, locked};
use crate::provider_profile::{Kind, Profile};
use crate::provider_stalker::{
    Answered, Given, Got, LinkAsk, Params, Told, answer_of, door_answer, js_number, own_id, shared,
    under_way,
};
use crate::provider_standing::{End, Standing, day_in, is_barred};
use crate::provider_values::{
    Js, Object, THROWN, as_number, is_array, is_true, maybe, of, or, pairs, parse_int, slice,
    template, text_of, trimmed, year_of,
};
use crate::provider_wire::{Param, Trouble, Wire, WireAsk, codings, header_text, query};
use crate::settings::js_trim;
use crate::upstream::Facts;
use serde_json::Value;
use std::collections::HashMap;
use std::ops::Range;
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::{Arc, Mutex, MutexGuard};

const API: &str = "/player_api.php";
/// Many services answer only players they know.
const AGENT: &str = "VLC/3.0.16 LibVLC/3.0.16";
const KEPT_MS: u64 = 6 * 3600 * 1000;
/// Something else in the place of a list: only so long that not every page view asks.
const PAGE_MS: u64 = 60_000;
const PICKED_MS: u64 = 10_000;
/// Titles on a page.
pub const PAGE: f64 = 14.0;
/// A longer list is read on a thread of its own.
const LONG: usize = 1 << 20;

/// What a list of titles is asked for with, as getMovies and getSeries take it: each as JSON, for
/// `movieId` comes back in the form it was given.
#[derive(Clone, Default)]
pub struct TitleAsk {
    pub category: Option<String>,
    pub page: Option<String>,
    pub movie: Option<String>,
    pub season: Option<String>,
    pub episode: Option<String>,
    pub search: Option<String>,
    pub sort: Option<String>,
}

impl TitleAsk {
    /// From the arguments of provider_door.rs, with this server's ids.
    pub fn from_args(args: &Value) -> TitleAsk {
        let of = |name: &str| args.get(name).map(Value::to_string);
        TitleAsk {
            category: of("category"),
            page: of("page"),
            movie: of("movieId"),
            season: of("seasonId"),
            episode: of("episodeId"),
            search: of("search"),
            sort: of("sort"),
        }
    }

    /// With the provider's own ids.
    pub fn own(mut self, slot: u64) -> TitleAsk {
        for written in [
            &mut self.category,
            &mut self.movie,
            &mut self.season,
            &mut self.episode,
        ]
        .into_iter()
        .flatten()
        {
            let shown = written.trim_matches('"');
            let own = portal_id(shown, slot);
            if own != shown {
                *written = written.replacen(shown, &own, 1);
            }
        }
        self
    }
}

/// When the subscription ends.
#[derive(Clone, Debug, PartialEq)]
pub enum Expiry {
    /// As the provider writes it, in JSON; `null`: it does not say.
    Text(String),
    /// Milliseconds since 1970. Node writes it with `toLocaleString`.
    At(f64),
}

/// The two lists of titles.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Titles {
    Movies,
    Shows,
}

/// The entries a page is cut from: their places in the list, searched and in order.
struct Picked {
    json: Arc<str>,
    rows: Arc<[Range<usize>]>,
    until: u64,
}

#[derive(Default)]
struct State {
    in_flight: HashMap<String, Told<Answered>>,
    /// The answers as they came, and until when.
    kept: HashMap<String, (Arc<str>, u64)>,
    picked: HashMap<String, Picked>,
    breaker: Breaker,
    brake: Brake,
    /// The last question the provider refused, until it answers one.
    refused_question: Option<String>,
    last_asked_at: u64,
    /// When the subscription ends (`Standing::ends`), and whether the account page calls it banned or disabled.
    ends: Option<Option<End>>,
    is_barred: bool,
}

/// What outlives a profile.
struct Parts {
    wire: Arc<dyn Wire>,
    clock: Arc<dyn Clock>,
    knobs: KnobsNow,
    paces: Paces,
    counts: Counts,
}

/// The client: of the active profile, or of none.
pub struct Xtream {
    parts: Arc<Parts>,
    account: Mutex<Option<Arc<Account>>>,
}

impl Xtream {
    /// Without a profile it answers nothing: see `switch`.
    pub fn new(
        wire: Arc<dyn Wire>,
        clock: Arc<dyn Clock>,
        pauses: Arc<dyn Pauses>,
        knobs: KnobsNow,
    ) -> Self {
        Xtream {
            parts: Arc::new(Parts {
                paces: Paces::new(clock.clone(), knobs.clone(), pauses),
                counts: Counts::default(),
                wire,
                clock,
                knobs,
            }),
            account: Mutex::new(None),
        }
    }

    /// Takes the active profile after an admin's action (a switch, an edit). The same account only has its
    /// lists and whatever failed before forgotten. None, or a profile of another kind: there is no Xtream
    /// provider.
    pub fn switch(&self, profile: Option<Profile>) {
        self.take(profile, true);
    }

    /// The same when the server starts: said again, it changes nothing.
    pub fn start(&self, profile: Option<Profile>) {
        self.take(profile, false);
    }

    /// From now on nothing is asked, until `switch`: the profile is about to change. Also the end.
    pub fn hold(&self) {
        if let Some(account) = self.account() {
            account.is_held.store(true, Ordering::Release);
        }
    }

    fn take(&self, profile: Option<Profile>, by_hand: bool) {
        let mut current = locked(&self.account);
        let profile = profile.filter(|profile| profile.kind == Kind::Xtream);
        if let (Some(account), Some(profile)) = (&*current, &profile)
            && account.is_that_of(profile)
        {
            account.slot.store(profile.slot, Ordering::Release);
            if by_hand {
                account.forget();
            }
            account.is_held.store(false, Ordering::Release);
            return;
        }
        if let Some(old) = current.take() {
            old.closed.store(true, Ordering::Release);
        }
        *current = profile.map(|profile| {
            Arc::new(Account {
                parts: self.parts.clone(),
                base: profile.direct_url(),
                facts: Arc::new(profile.facts()),
                slot: AtomicU64::new(profile.slot),
                profile,
                closed: AtomicBool::new(false),
                is_held: AtomicBool::new(false),
                packs_as_br: AtomicBool::new(false),
                state: Mutex::default(),
            })
        });
    }

    /// Whom questions go to; None: the active profile is no Xtream provider. Hold it for one need only:
    /// after a switch it answers `Trouble::Switched`.
    pub fn account(&self) -> Option<Arc<Account>> {
        locked(&self.account).clone()
    }

    pub fn counts(&self) -> &Counts {
        &self.parts.counts
    }

    /// As `Stalker::pace`.
    pub fn pace(&self) -> Vec<(u64, u64, u32)> {
        self.parts.paces.state()
    }

    /// For how long the account that was refused is left alone, and why (`Brake::left`).
    pub fn account_waits(&self) -> Option<(u64, &'static str)> {
        let account = self.account()?;
        let now = account.now();
        account.state().brake.left(now)
    }

    /// What it said of the account, without asking: only its account page says it (`expiry`).
    pub fn standing(&self) -> Standing {
        self.account().map_or_else(Standing::default, |account| {
            let state = account.state();
            let barred = state.is_barred.then_some("blocked");
            Standing {
                ends: state.ends,
                refused: barred.or(state.brake.refused()),
            }
        })
    }

    /// Whether it is known to be away or to want quiet: a failed sign-in is waited out, requests are paused, or
    /// too many failed in a row.
    pub fn is_away(&self) -> bool {
        let Some(account) = self.account() else {
            return true;
        };
        let (now, knobs) = (account.now(), (self.parts.knobs)());
        let is_stopped = {
            let mut state = account.state();
            state.brake.left(now).is_some() || state.breaker.is_open(now, &knobs)
        };
        is_stopped || self.pace().iter().any(|(_, paused, _)| *paused > 0)
    }
}

impl ProviderDoor for Xtream {
    /// Not for this one, whoever wires it asks elsewhere: TMDB's questions, and `Expiry` (the text depends on
    /// the server's zone).
    async fn ask_provider(&self, op: Op, args: Value) -> provider_door::Answer {
        use provider_door::Answer;
        let Some(account) = self.account() else {
            return Answer::Failed(None);
        };
        let got = match op {
            Op::Movies => {
                account
                    .movies(TitleAsk::from_args(&args), Way::Person)
                    .await
            }
            Op::Series => {
                account
                    .series(TitleAsk::from_args(&args), Way::Person)
                    .await
            }
            Op::MovieLink => account.movie_link(LinkAsk::from_args(&args)).await,
            Op::SeriesLink => account.series_link(LinkAsk::from_args(&args)).await,
            Op::Expiry | Op::TmdbSeason | Op::TmdbSeasonCount => return Answer::Failed(None),
        };
        door_answer(got)
    }
}

/// A profile's account at its provider.
pub struct Account {
    parts: Arc<Parts>,
    profile: Profile,
    /// The profile's id range: two profiles may hold one account.
    slot: AtomicU64,
    /// `http(s)://host:port`.
    base: String,
    facts: Arc<Facts>,
    closed: AtomicBool,
    /// `Xtream::hold`.
    is_held: AtomicBool,
    /// It packs its answers as `br` when that is offered, which nothing here unpacks.
    packs_as_br: AtomicBool,
    state: Mutex<State>,
}

impl Account {
    fn state(&self) -> MutexGuard<'_, State> {
        locked(&self.state)
    }

    pub fn slot(&self) -> u64 {
        self.slot.load(Ordering::Acquire)
    }

    fn is_that_of(&self, profile: &Profile) -> bool {
        let mine = &self.profile;
        self.base == profile.direct_url()
            && mine.username == profile.username
            && mine.password == profile.password
    }

    fn now(&self) -> u64 {
        self.parts.clock.now()
    }

    fn check_open(&self) -> Result<(), Trouble> {
        if self.closed.load(Ordering::Acquire) || self.is_held.load(Ordering::Acquire) {
            return Err(Trouble::Switched);
        }
        Ok(())
    }

    pub fn facts(&self) -> &Facts {
        &self.facts
    }

    pub fn may_reach_home(&self) -> bool {
        (self.parts.knobs)().home_network_streams
    }

    // ---- requests -------------------------------------------------------------------------------

    /// makeRequest. How long an answer is kept says `kept_for`; the guide of a channel is not (`is_kept` is
    /// false: it is stored elsewhere).
    async fn ask(
        self: &Arc<Self>,
        action: &'static str,
        params: Params,
        is_kept: bool,
        way: Way,
    ) -> Answered {
        self.check_open()?;
        let key = key_of(action, &params);
        let now = self.now();
        let told = {
            let mut state = self.state();
            state.last_asked_at = now;
            if is_kept && let Some((json, until)) = state.kept.get(&key) {
                if *until >= now {
                    return Ok(json.clone());
                }
                state.kept.remove(&key);
            }
            if state.breaker.is_open(now, &(self.parts.knobs)()) {
                return Err(Trouble::Open);
            }
            state.brake.check(now)?;
            // A person's request answers the background too, but not the other way round.
            let of_person = format!("person|{key}");
            let of_background = format!("background|{key}");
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
                        let answer = me.ask_provider(action, &params, &key, way).await;
                        let now = me.now();
                        let mut state = me.state();
                        if let Ok(json) = &answer
                            && is_kept
                            && let Some(for_ms) = kept_for(action, json)
                        {
                            // One that is never asked for again would stay for good.
                            state.kept.retain(|_, (_, until)| *until >= now);
                            state.kept.insert(key, (json.clone(), now + for_ms));
                        }
                        state.in_flight.remove(&its_place);
                        drop(state);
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

    async fn ask_provider(
        &self,
        action: &'static str,
        params: &Params,
        key: &str,
        way: Way,
    ) -> Answered {
        let went = AtomicBool::new(false);
        let its_went = &went;
        let send = move |background| async move {
            if let Some(answer) = self.before_it_goes(key, background)? {
                return Ok(answer);
            }
            its_went.store(true, Ordering::Release);
            self.send(action, params).await
        };
        let got = self.parts.paces.run(&self.base, (way, false), send).await;
        if !went.load(Ordering::Acquire) {
            // It never went out: the profile was switched, the provider wants quiet, the breaker opened,
            // or a person's request brought the answer meanwhile.
            return got;
        }
        self.note(action, key, &got);
        let status = got.as_ref().err().and_then(Trouble::status);
        let category = category_of(action);
        self.parts.counts.outcome(category, got.is_ok(), status);
        got
    }

    /// What may have changed while a request waited for its turn. Some: there is an answer by now.
    fn before_it_goes(&self, key: &str, background: bool) -> Result<Option<Arc<str>>, Trouble> {
        self.check_open()?;
        let now = self.now();
        let mut state = self.state();
        if state.breaker.is_open(now, &(self.parts.knobs)()) {
            return Err(Trouble::Open);
        }
        state.brake.check(now)?;
        let kept = state.kept.get(key).filter(|(_, until)| *until >= now);
        let kept = kept.map(|(json, _)| json.clone());
        Ok(if background { kept } else { None })
    }

    /// What an answer says of the provider: for the breaker, and for the brake.
    fn note(&self, action: &str, key: &str, got: &Answered) {
        let (now, knobs) = (self.now(), (self.parts.knobs)());
        let mut state = self.state();
        match got {
            Ok(json) if is_proper(action, json) => {
                state.breaker.success();
                state.refused_question = None;
                state.brake.reset();
                if action.is_empty() {
                    let user = member(json, "user_info");
                    let of = |name: &str| member(user?, name);
                    state.ends = Some(of("exp_date").and_then(day_in));
                    let status = of("status").map(|status| status.trim_matches('"'));
                    state.is_barred = status.is_some_and(is_barred);
                }
                return;
            }
            // The provider is up, but wants fewer requests; or gave a page.
            Ok(_) | Err(Trouble::RateLimited { .. }) => {}
            Err(_) => state.breaker.failure(now, &knobs),
        }
        let is_refusal = match got {
            Ok(json) => is_refused(json),
            Err(trouble) => matches!(trouble, Trouble::Refused(401 | 403)),
        };
        if !is_refusal {
            return;
        }
        let before = state.refused_question.replace(key.to_string());
        // Those that went out together with the first are one refusal.
        if before.is_some_and(|before| before != key) && state.brake.check(now).is_ok() {
            let wait = state.brake.failed(Failure::Refused, 0, now);
            drop(state);
            crate::log(serde_json::json!({
                "event": "provider_refuses_the_account", "next_try_in_ms": wait,
            }));
        }
    }

    async fn send(&self, action: &'static str, params: &Params) -> Answered {
        let mut all: Params = vec![
            ("username", self.profile.username.as_str().into()),
            ("password", self.profile.password.as_str().into()),
        ];
        if !action.is_empty() {
            all.push(("action", action.into()));
        }
        all.extend(params.iter().cloned());
        let url = format!("{}{API}?{}", self.base, query(&all));
        let name = if action.is_empty() { "?" } else { action };
        let got = loop {
            let is_br_offered = !self.packs_as_br.load(Ordering::Relaxed);
            // In Node's order.
            let headers = [
                ("Accept", "*/*"),
                ("User-Agent", AGENT),
                ("Accept-Encoding", codings(is_br_offered)),
                ("Host", ""),
                ("Connection", "keep-alive"),
            ];
            let headers = headers.map(|(name, value)| (name, header_text(value)));
            let ask = WireAsk {
                url: url.clone(),
                headers: headers.into(),
                timeout_ms: (self.parts.knobs)().provider_timeout_ms,
                facts: self.facts.clone(),
            };
            self.parts.counts.asked(&format!("portal ?/{name}"));
            let got = self.parts.wire.send(ask).await;
            let answered = match &got {
                Ok(_) => true,
                Err(broken) => broken.status.is_some(),
            };
            self.parts.counts.contact(answered, self.parts.clock.wall());
            if is_br_offered && matches!(&got, Err(broken) if broken.came_as_br()) {
                // Once, and never offered again. Every question here only reads.
                self.packs_as_br.store(true, Ordering::Relaxed);
                self.check_open()?;
                continue;
            }
            break got;
        };
        match got {
            Ok(reply) if (200..300).contains(&reply.status) => Ok(reply.data),
            Ok(reply) if reply.status == 429 => Err(Trouble::RateLimited {
                retry_after: reply.retry_after,
            }),
            Ok(reply) => Err(Trouble::Refused(reply.status)),
            Err(broken) => Err(Trouble::Broken(broken)),
        }
    }

    /// A list, empty when the provider has none. An error page, or the account refused with status 200, is a
    /// failure: as an empty list it would say that everything is gone.
    async fn list(self: &Arc<Self>, action: &'static str, params: Params, way: Way) -> Answered {
        let json = self.ask(action, params, true, way).await?;
        if is_list(&json) {
            return Ok(json);
        }
        Err(Trouble::Unreadable("the answer is no list"))
    }

    /// One title's own answer. A 200 can hold something else (the account refused, an error page): that
    /// is a failure, not a title without files, and it is not kept. `[]` is what PHP makes of none.
    async fn title_info(
        self: &Arc<Self>,
        action: &'static str,
        param: (&'static str, Param),
        way: Way,
    ) -> Answered {
        let json = self.ask(action, vec![param], true, way).await?;
        if is_proper(action, &json) {
            return Ok(json);
        }
        Err(Trouble::Unreadable("the answer is not about a title"))
    }

    /// The address of a file or a channel: `ending` is its id and what follows it.
    fn address(&self, base: &str, kind: &str, ending: &str) -> String {
        let (user, password) = (&self.profile.username, &self.profile.password);
        format!("{base}/{kind}/{user}/{password}/{ending}")
    }

    // ---- what a provider is asked (src/providers/Provider.ts) ---------------------------------------

    /// getToken: whether the account is good, `"valid"` or `null`.
    pub async fn token(self: &Arc<Self>) -> Got {
        let slot = self.slot();
        let json = self.ask("", Vec::new(), true, Way::Person).await?;
        let user = of(Some(&json), "user_info")?;
        let is_good = is_true(user) && maybe(user, "auth") == Some("1");
        let answer = if is_good { "\"valid\"" } else { "null" };
        Ok(given(slot, answer.into()))
    }

    /// getExpiry, but for the writing of a date.
    pub async fn expiry(self: &Arc<Self>) -> Result<Expiry, Trouble> {
        let json = self.ask("", Vec::new(), true, Way::Person).await?;
        let end = maybe(of(Some(&json), "user_info")?, "exp_date");
        Ok(match end {
            Some(end) if is_true(Some(end)) => {
                if as_number(Some(end)).is_nan() {
                    Expiry::Text(end.to_string())
                } else {
                    Expiry::At(parse_int(Some(end), false) * 1000.0)
                }
            }
            _ => Expiry::Text("null".into()),
        })
    }

    pub async fn channel_groups(self: &Arc<Self>, way: Way) -> Got {
        self.groups("get_live_categories", way).await
    }

    pub async fn movie_groups(self: &Arc<Self>, way: Way) -> Got {
        self.groups("get_vod_categories", way).await
    }

    pub async fn series_groups(self: &Arc<Self>, way: Way) -> Got {
        self.groups("get_series_categories", way).await
    }

    async fn groups(self: &Arc<Self>, action: &'static str, way: Way) -> Got {
        let slot = self.slot();
        let json = self.list(action, Vec::new(), way).await?;
        let mut groups = Vec::new();
        for at in entries(&json, 0).into_iter().flatten() {
            let group = Some(&json[at]);
            let name = of(group, "category_name")?;
            let made = Object::new()
                .put("id", maybe(group, "category_id"))
                .put("title", name)
                .number("number", 0.0)
                .put("alias", name)
                .number("censored", 0.0);
            groups.push(made.end());
        }
        Ok(given(slot, format!("{{\"js\":[{}]}}", groups.join(","))))
    }

    pub async fn channels(self: &Arc<Self>, way: Way) -> Got {
        let slot = self.slot();
        let json = self.list("get_live_streams", Vec::new(), way).await?;
        let mut channels = Vec::new();
        for at in entries(&json, 0).into_iter().flatten() {
            let channel = Some(&json[at]);
            let id = of(channel, "stream_id")?;
            let ending = format!("{}.m3u8", template(id)?);
            let made = Object::new()
                .put("id", id)
                .put("name", maybe(channel, "name"))
                .text("cmd", &self.address(&self.base, "live", &ending))
                .put("number", maybe(channel, "num"))
                .put("logo", maybe(channel, "stream_icon"))
                .put("tv_genre_id", maybe(channel, "category_id"))
                .text("censored", "0");
            channels.push(made.end());
        }
        let count = channels.len();
        Ok(given(slot, page_of(count, count, &channels)))
    }

    /// The link is the command itself.
    pub fn channel_link(&self, cmd: &str) -> Given {
        let link = Object::new().text("id", "0").text("name", "");
        link_of(self.slot(), link.text("cmd", cmd))
    }

    /// getVodLinkByCmd: as above.
    pub fn command_link(&self, cmd: &str) -> Given {
        link_of(self.slot(), Object::new().text("cmd", cmd))
    }

    /// getEPG: a channel's next programmes. An empty list is a channel without a guide, no failure.
    pub async fn guide(self: &Arc<Self>, channel: &str, way: Way) -> Got {
        let slot = self.slot();
        let params = vec![
            ("stream_id", Param::Text(portal_id(channel, slot))),
            ("limit", "24".into()),
        ];
        let json = self.ask("get_short_epg", params, false, way).await?;
        if !is_proper("get_short_epg", &json) {
            return Err(Trouble::Unreadable("the answer is no guide"));
        }
        let programmes = programmes_of(&json)?.join(",");
        let json = format!("{{\"js\":[{programmes}]}}").into();
        Ok(Given { json, slot })
    }

    pub async fn movies(self: &Arc<Self>, ask: TitleAsk, way: Way) -> Got {
        let slot = self.slot();
        let ask = ask.own(slot);
        let (movie, episode) = (ask.movie.as_deref(), ask.episode.as_deref());
        // The apps' way to an episode's file: `movieId` is the show's then.
        if is_true(episode) && as_number(episode) > 0.0 && is_true(movie) {
            let found = self.episode(movie, episode, way).await?;
            let found: Vec<String> = found.into_iter().collect();
            return Ok(given(slot, page_of(found.len(), 1, &found)));
        }
        if is_true(movie) && as_number(movie) != 0.0 {
            let found: Vec<String> = self.film(movie, way).await?.into_iter().collect();
            return Ok(given(slot, page_of(found.len(), 1, &found)));
        }
        self.titles(slot, Titles::Movies, &ask, way).await
    }

    pub async fn series(self: &Arc<Self>, ask: TitleAsk, way: Way) -> Got {
        let slot = self.slot();
        let ask = ask.own(slot);
        let (show, season) = (ask.movie.as_deref(), ask.season.as_deref());
        if is_true(show) && is_true(season) {
            let param = ("series_id", param_of(show)?);
            let json = self.title_info("get_series_info", param, way).await?;
            let episodes = self.season_of(&json, &template(season)?)?;
            let page = slice_of(episodes.len(), ask.page.as_deref());
            let made = page_of(episodes.len(), PAGE as usize, &episodes[page]);
            return Ok(given(slot, made));
        }
        if is_true(show) && as_number(show) != 0.0 {
            let param = ("series_id", param_of(show)?);
            let json = self.title_info("get_series_info", param, way).await?;
            let seasons = seasons_of(&json)?;
            let count = seasons.len();
            return Ok(given(slot, page_of(count, count, &seasons)));
        }
        self.titles(slot, Titles::Shows, &ask, way).await
    }

    /// The address of a film's file: its ending is in the film's own answer, `mp4` when that is not to
    /// be had.
    pub async fn movie_link(self: &Arc<Self>, ask: LinkAsk) -> Got {
        let slot = self.slot();
        let id = js_number(&own_id(ask.id, slot));
        let param = ("vod_id", id.as_str().into());
        let ending = match self
            .ask("get_vod_info", vec![param], true, Way::Person)
            .await
        {
            Err(Trouble::Switched) => return Err(Trouble::Switched),
            Err(_) => None,
            Ok(json) => {
                let ending = |of: &str| maybe(maybe(Some(&json), of), "container_extension");
                let ending = or(ending("movie_data"), ending("info"));
                is_true(ending).then(|| template(ending)).transpose()?
            }
        };
        Ok(self.file_link(slot, "movie", &id, ending))
    }

    /// The same for an episode; `series` is its show.
    pub async fn series_link(self: &Arc<Self>, ask: LinkAsk) -> Got {
        let slot = self.slot();
        let id = js_number(&own_id(ask.id, slot));
        let param = ("series_id", own_id(ask.series, slot));
        let ending = match self
            .ask("get_series_info", vec![param], true, Way::Person)
            .await
        {
            Err(Trouble::Switched) => return Err(Trouble::Switched),
            Err(_) => None,
            Ok(json) => ending_of_episode(&json, &id).unwrap_or_default(),
        };
        Ok(self.file_link(slot, "series", &id, ending))
    }

    fn file_link(&self, slot: u64, kind: &str, id: &str, ending: Option<String>) -> Given {
        let ending = ending.as_deref().unwrap_or("mp4");
        let address = self.address(&self.base, kind, &format!("{id}.{ending}"));
        link_of(slot, Object::new().text("cmd", &address))
    }

    /// clearCache, and an edit of the profile that leaves the account as it is: whatever failed before
    /// counts no more.
    pub fn forget(&self) {
        let mut state = self.state();
        state.kept.clear();
        state.picked.clear();
        state.breaker.reset();
        state.brake.reset();
        state.refused_question = None;
        drop(state);
        self.parts.paces.lift(&self.base);
    }

    /// isIdle: nothing asked for longer than `ms`.
    pub fn is_idle(&self, ms: u64) -> bool {
        self.now().saturating_sub(self.state().last_asked_at) > ms
    }

    // ---- titles ---------------------------------------------------------------------------------

    async fn film(self: &Arc<Self>, id: Js<'_>, way: Way) -> Result<Option<String>, Trouble> {
        let param = ("vod_id", param_of(id)?);
        let json = self.title_info("get_vod_info", param, way).await?;
        let info = maybe(Some(&json), "info");
        if !is_true(info) {
            return Ok(None);
        }
        let file = maybe(Some(&json), "movie_data");
        let field = |name: &str| maybe(info, name);
        let ending = or(
            field("container_extension"),
            maybe(file, "container_extension"),
        );
        let ending = template(or(ending, Some("\"mp4\"")))?;
        let ending = format!("{}.{ending}", template(id)?);
        let empty = Some("\"\"");
        let about = "No description available";
        let made = Object::new()
            .put("id", id)
            .put("name", or(or(field("name"), maybe(file, "name")), empty))
            // Always http here, whatever the profile says: so does Node.
            .text(
                "cmd",
                &self.address(&self.profile.plain_url(), "movie", &ending),
            )
            .put(
                "screenshot_uri",
                or(or(field("cover_big"), field("movie_image")), empty),
            )
            .put("category_id", or(field("category_id"), empty))
            .number("time", time_of(field("added")))
            .put("rating_imdb", or(field("rating"), Some("\"0\"")))
            .number("runtime", minutes_of(info)?)
            .put(
                "description",
                Some(&trimmed(or(field("description"), field("plot")), about)?),
            )
            .put("director", Some(&trimmed(field("director"), "-")?))
            .put(
                "actors",
                Some(&trimmed(or(field("actors"), field("cast")), "-")?),
            )
            .put("year", Some(&year_of(field("releasedate"), "-")?))
            .put("country", Some(&trimmed(field("country"), "-")?))
            .put("genres_str", Some(&trimmed(field("genre"), "-")?));
        Ok(Some(made.end()))
    }

    /// findEpisode: one episode of a show, as a season's list has it.
    async fn episode(
        self: &Arc<Self>,
        show: Js<'_>,
        episode: Js<'_>,
        way: Way,
    ) -> Result<Option<String>, Trouble> {
        let param = ("series_id", param_of(show)?);
        let json = self.title_info("get_series_info", param, way).await?;
        let wanted = template(episode)?;
        for (season, list) in pairs(maybe(Some(&json), "episodes")) {
            for at in entries(list, 0).into_iter().flatten() {
                let found = Some(&list[at]);
                if template(of(found, "id")?)? == wanted {
                    let made = self.episode_of(&json, found, &season, &self.base)?;
                    return Ok(Some(made.end()));
                }
            }
        }
        Ok(None)
    }

    /// The fields every answer has of an episode.
    fn episode_of(
        &self,
        json: &str,
        episode: Js<'_>,
        season: &str,
        base: &str,
    ) -> Result<Object, Trouble> {
        let info = of(episode, "info")?;
        let show = maybe(Some(json), "info");
        let number = maybe(episode, "episode_num");
        let title = maybe(episode, "title");
        let title = match title {
            Some(title) if is_true(Some(title)) => title.to_string(),
            _ => quoted(&format!("Episode {}", template(number)?)),
        };
        let id = maybe(episode, "id");
        let ending = or(maybe(episode, "container_extension"), Some("\"mp4\""));
        let ending = format!("{}.{}", template(id)?, template(ending)?);
        Ok(Object::new()
            .put("id", id)
            .put("name", Some(&title))
            .text("cmd", &self.address(base, "series", &ending))
            .put(
                "screenshot_uri",
                or(maybe(info, "movie_image"), maybe(show, "cover")),
            )
            .put("category_id", maybe(show, "category_id"))
            .number("time", minutes_of(info)?)
            .put("rating_imdb", maybe(show, "rating"))
            .put("series", Some("[]"))
            .number("is_episode", 1.0)
            .number("series_number", parse_int(Some(&quoted(season)), false))
            .number("episode_number", parse_int(number, false)))
    }

    /// The episodes of one season, with what is known of them.
    fn season_of(&self, json: &str, season: &str) -> Result<Vec<String>, Trouble> {
        let seasons = pairs(maybe(Some(json), "episodes"));
        let Some((_, list)) = seasons.iter().find(|(name, _)| name == season) else {
            return Ok(Vec::new());
        };
        let show = maybe(Some(json), "info");
        let base = self.profile.plain_url();
        let mut episodes = Vec::new();
        for at in entries(list, 0).into_iter().flatten() {
            let episode = Some(&list[at]);
            let info = of(episode, "info")?;
            let either = |name: &str| or(maybe(info, name), maybe(show, name));
            let made = self
                .episode_of(json, episode, season, &base)?
                .put(
                    "description",
                    Some(&trimmed(either("plot"), "No description available")?),
                )
                .put("director", Some(&trimmed(either("director"), "-")?))
                .put("actors", Some(&trimmed(either("cast"), "-")?))
                .put("genres_str", Some(&trimmed(maybe(show, "genre"), "-")?))
                .put("year", Some(&year_of(either("releaseDate"), "-")?))
                .put("country", Some(&trimmed(maybe(show, "country"), "-")?));
            episodes.push(made.end());
        }
        Ok(episodes)
    }

    /// A page of the films or the shows: the whole list is asked for, and cut here.
    async fn titles(self: &Arc<Self>, slot: u64, kind: Titles, ask: &TitleAsk, way: Way) -> Got {
        let (category, search, sort) = (
            ask.category.as_deref(),
            ask.search.as_deref(),
            ask.sort.as_deref(),
        );
        // `value ?? other`.
        let text_or = |value: Js<'_>, other: &str| match value {
            None | Some("null") => Ok(other.to_string()),
            _ => template(value),
        };
        let key = format!(
            "{kind:?}:{}:{}:{}",
            text_or(category, "*")?,
            text_or(search, "")?,
            text_or(sort, "")?
        );
        let now = self.now();
        let picked = {
            let state = self.state();
            let picked = state.picked.get(&key).filter(|p| p.until >= now);
            picked.map(|p| (p.json.clone(), p.rows.clone()))
        };
        let (json, rows) = match picked {
            Some(picked) => picked,
            None => {
                let action = match kind {
                    Titles::Movies => "get_vod_streams",
                    Titles::Shows => "get_series",
                };
                let mut params = Vec::new();
                if is_true(category) && !matches!(category, Some("\"*\"" | "\"0\"")) {
                    params.push(("category_id", param_of(category)?));
                }
                let json = self.list(action, params, way).await?;
                let rows = pick(kind, json.clone(), search, sort).await?;
                let now = self.now();
                let mut state = self.state();
                state.picked.retain(|_, p| p.until >= now);
                let picked = Picked {
                    json: json.clone(),
                    rows: rows.clone(),
                    until: now + PICKED_MS,
                };
                state.picked.insert(key, picked);
                (json, rows)
            }
        };
        let page = &rows[slice_of(rows.len(), ask.page.as_deref())];
        let page = page.iter().map(|at| {
            let title = Some(&json[at.clone()]);
            match kind {
                Titles::Movies => self.movie_of(title),
                Titles::Shows => show_of(title),
            }
        });
        let page = page.collect::<Result<Vec<String>, Trouble>>()?;
        Ok(given(slot, page_of(rows.len(), PAGE as usize, &page)))
    }

    /// A film as the list has it.
    fn movie_of(&self, movie: Js<'_>) -> Result<String, Trouble> {
        let id = of(movie, "stream_id")?;
        let seconds = maybe(movie, "duration_secs");
        let runtime = match is_true(seconds) {
            true => (parse_int(seconds, false) / 60.0).floor(),
            false => 0.0,
        };
        let ending = template(maybe(movie, "container_extension"))?;
        let ending = format!("{}.{ending}", template(id)?);
        let made = Object::new()
            .put("id", id)
            .put("name", maybe(movie, "name"))
            .text("cmd", &self.address(&self.base, "movie", &ending))
            .put("screenshot_uri", maybe(movie, "stream_icon"))
            .put("category_id", maybe(movie, "category_id"))
            .number("time", time_of(maybe(movie, "added")))
            .put("rating_imdb", maybe(movie, "rating"))
            .number("runtime", runtime);
        Ok(made.end())
    }
}

/// An answer with its ids in the profile's range: the one it was asked with, whatever was saved since.
pub fn given(slot: u64, json: String) -> Given {
    let json = scoped_answer(json.into(), slot);
    Given { json, slot }
}

fn link_of(slot: u64, link: Object) -> Given {
    let json = Object::new().put("js", Some(&link.end())).end().into();
    Given { json, slot }
}

/// Equal for equal questions.
fn key_of(action: &str, params: &Params) -> String {
    let mut params: Vec<_> = params.iter().collect();
    params.sort_by_key(|(name, _)| *name);
    let mut key = action.to_string();
    for (name, value) in params {
        key.push('|');
        key.push_str(name);
        key.push(':');
        key.push_str(value.as_key());
    }
    key
}

/// Whether the answer is one to `action`: only such a one is kept, and says that the provider is well.
fn is_proper(action: &str, json: &str) -> bool {
    let has = |names: &[&str]| names.iter().any(|name| member(json, name).is_some());
    match action {
        "" => has(&["user_info"]) && !is_refused(json),
        "get_vod_info" | "get_series_info" => {
            json == "[]" || has(&["info", "movie_data", "episodes", "seasons"])
        }
        // One without listings is a channel without a guide.
        "get_short_epg" => is_list(json) || (json.starts_with('{') && !has(&["user_info"])),
        _ => is_list(json),
    }
}

/// How long an answer is kept; None: it is not.
fn kept_for(action: &str, json: &str) -> Option<u64> {
    let is_of_title = matches!(action, "get_vod_info" | "get_series_info");
    match is_proper(action, json) {
        true => Some(KEPT_MS),
        false => (!is_of_title).then_some(PAGE_MS),
    }
}

/// `{"user_info":{"auth":0}}`, which a provider gives with status 200 when it does not take the account.
fn is_refused(json: &str) -> bool {
    let auth = member(json, "user_info").and_then(|user| member(user, "auth"));
    matches!(auth, Some("0" | "\"0\"" | "false"))
}

/// xtream-client.ts classifyXtreamRequest.
fn category_of(action: &str) -> &'static str {
    match action {
        "" => "auth",
        a if a.contains("live") => "live",
        a if a.contains("series") => "series",
        a if a.contains("vod") || a.contains("movie") => "movie",
        a if a.contains("epg") => "epg",
        _ => "other",
    }
}

/// A value of a question as axios writes it in an address.
fn param_of(value: Js<'_>) -> Result<Param, Trouble> {
    match value {
        None => Ok(Param::Undefined),
        Some("null") => Ok(Param::Null),
        Some(_) => template(value).map(Param::Text),
    }
}

/// `{js: {total_items, max_page_items, data}}`.
pub fn page_of(total: usize, on_page: usize, data: &[String]) -> String {
    let data = data.join(",");
    format!("{{\"js\":{{\"total_items\":{total},\"max_page_items\":{on_page},\"data\":[{data}]}}}}")
}

/// Which of `len` entries are on `page` (from 1; none, "" and 0 are 1).
pub fn slice_of(len: usize, page: Js<'_>) -> Range<usize> {
    let page = if is_true(page) { as_number(page) } else { 1.0 };
    let start = (page - 1.0) * PAGE;
    slice(len, start, start + PAGE)
}

/// `value ? parseInt(value) : 0`.
fn time_of(value: Js<'_>) -> f64 {
    if is_true(value) {
        parse_int(value, false)
    } else {
        0.0
    }
}

/// When a show changed, else when it came.
fn time_of_show(show: Js<'_>) -> f64 {
    let (changed, added) = (maybe(show, "last_modified"), maybe(show, "added"));
    time_of(or(changed, added))
}

/// How long a film or an episode is, from its `info`.
fn minutes_of(info: Js<'_>) -> Result<f64, Trouble> {
    let (seconds, duration) = (maybe(info, "duration_secs"), maybe(info, "duration"));
    if is_true(seconds) {
        return Ok((parse_int(seconds, false) / 60.0).floor());
    }
    if !is_true(duration) {
        return Ok(0.0);
    }
    // parseDurationToMinutes: "01:30:29".
    let text = text_of(duration)?;
    let number = |text: &str| {
        let n = parse_int(Some(&quoted(text)), true);
        if n.is_nan() { 0.0 } else { n }
    };
    let parts: Vec<&str> = text.split(':').collect();
    Ok(match parts[..] {
        // Math.round: a half goes up.
        [hours, minutes, seconds] => {
            number(hours) * 60.0 + number(minutes) + (number(seconds) / 60.0 + 0.5).floor()
        }
        _ => number(&text),
    })
}

/// A show as the list has it.
fn show_of(show: Js<'_>) -> Result<String, Trouble> {
    let made = Object::new()
        .put("id", of(show, "series_id")?)
        .put("name", maybe(show, "name"))
        .text("cmd", "")
        .put("screenshot_uri", maybe(show, "cover"))
        .put("category_id", maybe(show, "category_id"))
        .number("time", time_of_show(show))
        .put("rating_imdb", maybe(show, "rating"))
        .put("series", Some("[]"))
        .number("is_series", 1.0);
    Ok(about_show(made, show)?.end())
}

/// What is known of a show, at the end of an answer.
fn about_show(made: Object, show: Js<'_>) -> Result<Object, Trouble> {
    let field = |name: &str| maybe(show, name);
    Ok(made
        .put(
            "description",
            Some(&trimmed(field("plot"), "No description available")?),
        )
        .put("director", Some(&trimmed(field("director"), "-")?))
        .put("actors", Some(&trimmed(field("cast"), "-")?))
        .put("genres_str", Some(&trimmed(field("genre"), "-")?))
        .put("year", Some(&year_of(field("releaseDate"), "-")?))
        .put("country", Some(&trimmed(field("country"), "-")?)))
}

/// A show's seasons.
fn seasons_of(json: &str) -> Result<Vec<String>, Trouble> {
    let show = maybe(Some(json), "info");
    let mut seasons = Vec::new();
    for (season, list) in pairs(maybe(Some(json), "episodes")) {
        // Node reads its episodes too, and fails where one can't be read.
        for at in entries(list, 0).into_iter().flatten() {
            minutes_of(of(Some(&list[at]), "info")?)?;
        }
        let made = Object::new()
            .text("id", &season)
            .text("name", &format!("Season {season}"))
            .text("cmd", "")
            .put("screenshot_uri", maybe(show, "cover"))
            .put("category_id", maybe(show, "category_id"))
            .number("time", 0.0)
            .put("rating_imdb", maybe(show, "rating"))
            .put("series", Some("[]"))
            .number("is_season", 1.0);
        seasons.push(about_show(made, show)?.end());
    }
    Ok(seasons)
}

/// The ending of an episode's file, from its show's answer: None when that does not say.
fn ending_of_episode(json: &str, id: &str) -> Result<Option<String>, Trouble> {
    let id = as_number(Some(&quoted(id)));
    for (_, list) in pairs(maybe(Some(json), "episodes")) {
        for at in entries(list, 0).into_iter().flatten() {
            let episode = Some(&list[at]);
            if as_number(of(episode, "id")?) == id {
                let ending = maybe(episode, "container_extension");
                if is_true(ending) {
                    return template(ending).map(Some);
                }
                // The next season may have it.
                break;
            }
        }
    }
    Ok(None)
}

/// The places of the titles a search leaves, in the order asked for.
async fn pick(
    kind: Titles,
    json: Arc<str>,
    search: Js<'_>,
    sort: Js<'_>,
) -> Result<Arc<[Range<usize>]>, Trouble> {
    let lower = |value: Js<'_>| match is_true(value) {
        true => text_of(value).map(|text| Some(text.to_lowercase())),
        false => Ok(None),
    };
    let sort = lower(sort)?;
    // Node looks at it once for each title: with none, it never fails.
    let search = match lower(search) {
        Err(_) if &*json == "[]" => None,
        search => search?,
    };
    if json.len() < LONG {
        return picked(kind, &json, search, sort);
    }
    tokio::task::spawn_blocking(move || picked(kind, &json, search, sort))
        .await
        .unwrap_or(Err(THROWN))
}

fn picked(
    kind: Titles,
    json: &str,
    search: Option<String>,
    sort: Option<String>,
) -> Result<Arc<[Range<usize>]>, Trouble> {
    let mut rows = Vec::new();
    for at in entries(json, 0).into_iter().flatten() {
        let title = Some(&json[at.clone()]);
        // One title that can't be read fails the whole list, as in Node.
        match kind {
            Titles::Movies => of(title, "stream_id").map(|_| ())?,
            Titles::Shows => show_of(title).map(|_| ())?,
        }
        rows.push(at);
    }
    let name = |at: &Range<usize>| text_of(maybe(Some(&json[at.clone()]), "name"));
    if let Some(search) = search {
        let mut found = Vec::new();
        for at in rows {
            if name(&at)?.to_lowercase().contains(&search) {
                found.push(at);
            }
        }
        rows = found;
    }
    let time = |at: &Range<usize>| {
        let title = Some(&json[at.clone()]);
        match kind {
            Titles::Movies => time_of(maybe(title, "added")),
            Titles::Shows => time_of_show(title),
        }
    };
    let by_time = |rows: &mut Vec<Range<usize>>, sign: f64| {
        let mut timed: Vec<(f64, Range<usize>)> = rows
            .drain(..)
            .map(|at| {
                let time = time(&at) * sign;
                (if time.is_nan() { f64::INFINITY } else { time }, at)
            })
            .collect();
        // 0 and -0 are one time.
        timed.sort_by(|a, b| (a.0 + 0.0).total_cmp(&(b.0 + 0.0)));
        rows.extend(timed.into_iter().map(|(_, at)| at));
    };
    match sort.as_deref() {
        Some("latest" | "added") => by_time(&mut rows, -1.0),
        Some("oldest") => by_time(&mut rows, 1.0),
        // One title is compared with none.
        Some("alphabetic" | "name") if rows.len() > 1 => {
            let mut named = Vec::with_capacity(rows.len());
            for at in rows.drain(..) {
                named.push((key_of_name(&name(&at)?), at));
            }
            named.sort_by(|a, b| a.0.cmp(&b.0));
            rows.extend(named.into_iter().map(|(_, at)| at));
        }
        _ => {}
    }
    Ok(rows.into())
}

/// What a name sorts by; the characters channel_order.rs doesn't know are left out.
pub fn key_of_name(name: &str) -> Box<[u8]> {
    if let Some(key) = sort_key(name) {
        return key;
    }
    let known = |c: &char| sort_key(c.encode_utf8(&mut [0; 4])).is_some();
    let rest: String = name.chars().filter(known).collect();
    // Known one by one, but not together: marks that depend on each other.
    sort_key(&rest).unwrap_or_else(|| rest.as_bytes().into())
}

/// A channel's programmes, from the short guide.
fn programmes_of(json: &str) -> Result<Vec<String>, Trouble> {
    let listings = match is_list(json) {
        true => Some(json),
        false => maybe(Some(json), "epg_listings").filter(|list| is_array(Some(list))),
    };
    let mut programmes = Vec::new();
    let Some(listings) = listings else {
        return Ok(programmes);
    };
    for at in entries(listings, 0).into_iter().flatten() {
        let programme = Some(&listings[at]);
        let title = of(programme, "title")?;
        let time = |stamp: &str, text: &str| -> Result<String, Trouble> {
            match maybe(programme, stamp) {
                Some(stamp) if is_true(Some(stamp)) => Ok(stamp.to_string()),
                _ => time_in(maybe(programme, text)),
            }
        };
        let made = Object::new()
            .put("start_timestamp", Some(&time("start_timestamp", "start")?))
            .put("stop_timestamp", Some(&time("stop_timestamp", "end")?))
            .put("name", Some(&title_of(title)));
        programmes.push(made.end());
    }
    Ok(programmes)
}

/// decodeBase64Safe: a title is often base64; one that reads as something else is one already. As JSON.
fn title_of(title: Js<'_>) -> String {
    let Some(title) = title.filter(|title| is_true(Some(title))) else {
        return "\"\"".into();
    };
    opened(title).map_or_else(|| title.to_string(), |text| quoted(&text))
}

fn opened(title: &str) -> Option<String> {
    // The text as it is meant: PHP writes a `/` as `\/`.
    let text = text_of(Some(title)).ok()?;
    let letters = text.trim_end_matches('=');
    let is_base64 = !letters.is_empty()
        && text.len() - letters.len() <= 2
        && text.len().is_multiple_of(4)
        && letters
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'+' | b'/'));
    if !is_base64 {
        return None;
    }
    let bytes = crate::crypto::base64_decode(&text)?;
    let text = String::from_utf8_lossy(&bytes).into_owned();
    // `/^[\x20-\x7E\s -�]+$/`, which halves of a pair pass too.
    let is_readable = |c: char| matches!(c, '\t'..='\r' | ' '..='~' | '\u{a0}'..='\u{fffd}' | '\u{10000}'..='\u{10ffff}');
    text.chars().all(is_readable).then_some(text)
}

/// `value ? parseDateTimeToTimestamp(value) : ""`: seconds since 1970, as JSON text.
fn time_in(value: Js<'_>) -> Result<String, Trouble> {
    if !is_true(value) {
        return Ok("\"\"".into());
    }
    let text = text_of(value)?;
    let seconds = usual_time(&text).or_else(|| zoned_time(&text));
    Ok(seconds.map_or_else(|| "\"NaN\"".into(), |s| format!("\"{s}\"")))
}

/// A number of exactly `digits` digits at the start of the text, and what follows it.
fn digits(text: &str, digits: usize) -> Option<(i64, &str)> {
    let (number, rest) = text.split_at_checked(digits)?;
    let is_number = number.bytes().all(|b| b.is_ascii_digit());
    is_number
        .then(|| number.parse().ok())
        .flatten()
        .map(|n| (n, rest))
}

/// "2027-01-15" at the start of the text, and what follows it.
fn date(text: &str) -> Option<([i64; 3], &str)> {
    let (year, rest) = digits(text, 4)?;
    let (month, rest) = digits(rest.strip_prefix('-')?, 2)?;
    let (day, rest) = digits(rest.strip_prefix('-')?, 2)?;
    Some(([year, month, day], rest))
}

/// "08:00:00" at the start of the text, and what follows it.
fn clock(text: &str) -> Option<(i64, &str)> {
    let (hours, rest) = digits(text, 2)?;
    let (minutes, rest) = digits(rest.strip_prefix(':')?, 2)?;
    let (seconds, rest) = digits(rest.strip_prefix(':')?, 2)?;
    Some((hours * 3600 + minutes * 60 + seconds, rest))
}

/// "2027-01-15 08:00:00", read as UTC; a day or hour that is none goes on into the next.
fn usual_time(text: &str) -> Option<i64> {
    let (day, rest) = date(text)?;
    let time = js_trim(rest);
    // There is space between, and none after.
    if time.len() == rest.len() || !rest.ends_with(time) {
        return None;
    }
    let (seconds, rest) = clock(time)?;
    let [year, month, day] = day;
    // Date.UTC: 0 to 99 are of the last century.
    let year = if year < 100 { year + 1900 } else { year };
    rest.is_empty()
        .then(|| days_to(year, month, day) * 86_400 + seconds)
}

/// The forms whose zone is certain: a date alone, or with a time and `Z`.
fn zoned_time(text: &str) -> Option<i64> {
    let ([year, month, day], rest) = date(text)?;
    if !(1..=12).contains(&month) || !(1..=31).contains(&day) {
        return None;
    }
    let days = days_to(year, month, day) * 86_400;
    if rest.is_empty() {
        return Some(days);
    }
    let (seconds, rest) = clock(rest.strip_prefix('T')?)?;
    let rest = rest.strip_suffix('Z')?;
    let is_whole = rest.is_empty()
        || rest
            .strip_prefix('.')
            .is_some_and(|part| !part.is_empty() && part.bytes().all(|b| b.is_ascii_digit()));
    (is_whole && seconds < 86_400).then_some(days + seconds)
}

/// Days from 1970 to a day; a month or day out of its range counts on from there.
pub fn days_to(year: i64, month: i64, day: i64) -> i64 {
    let year = year + (month - 1).div_euclid(12);
    let month = (month - 1).rem_euclid(12) + 1;
    // Howard Hinnant's days-from-civil, for the first of the month.
    let (y, m) = if month <= 2 {
        (year - 1, month + 9)
    } else {
        (year, month - 3)
    };
    let era = y.div_euclid(400);
    let of_era = y.rem_euclid(400);
    let of_year = (153 * m + 2) / 5;
    era * 146_097 + of_era * 365 + of_era / 4 - of_era / 100 + of_year - 719_468 + day - 1
}

#[cfg(test)]
#[path = "provider_xtream_tests.rs"]
mod tests;
