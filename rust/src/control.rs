//! The control socket: how the Node server talks to Rust about the areas Rust now owns.
//! A Unix socket beside Node's own, in the front door's private folder (a loopback port on
//! Windows); every request must carry this start's token in `x-portalcast-front`.
//!
//!   POST /security/event    {kind, ip, userId?, path?, detail?, userAgent?}   -> 204
//!   POST /security/ban      {ip, reason, ms}                                  -> 204
//!   POST /security/unban    {ip}                                              -> {"had": bool}
//!   GET  /security/bans                                                       -> [{ip, until, reason}]
//!   POST /settings/changed  (Admin › Settings saved: read them again)         -> 204
//!   GET  /access-log        lines for requests answered in Rust, streamed (access_log.rs)
//!   POST /accounts/forget   {userId}: an admin changed this account (route_gate.rs)  -> 204
//!   POST /answers/stamp     {iptv, catalogVersion, homeVersion}: what every /api answer carries (api.rs) -> 204
//!   GET /catalog/held        the newest catalog file tried here, and whether it opened -> {file, bytes, modifiedMs, ok} or null
//!   POST /cleanup/daily, /cleanup/pages, /cleanup/images   the nightly clean-up (cleanup.rs) -> {summary}, or 500 {error}
//!   POST /keys/subtitles      {openSubtitles}: the key built into the server, for searches here; never logged -> 204
//!   POST /tokens/put        new stream links and the reused ones (src/infra/streamTokenOwner.ts) -> {refused, missing}
//!   POST /tokens/resolve    what a stream link is, for a request that came without the answer -> verdict
//!   POST /tokens/end        {viewers, at}: an admin switched this viewer off or the like in Node: their links made until then end, and what is open on them -> 204
//!   POST /sports/leagues    the leagues and games Sports uses (src/infra/sportsOnline.ts, sports.rs) -> 204
//!   POST /home/online       {tzOffsetMin, chartCountry, trending, netflix, countries, onAir}: the online lists Home uses (home_facts.rs) -> 204
//!   POST /db/backup         {folder, keep, day}: the nightly backup (backup.rs) -> {summary}
//!   POST /names/forget      {addresses}: an admin saved them, where they lead is judged anew (upstream.rs) -> 204
//!   POST /provider/switch   {reason: "start" | "admin", defaults, direct}: which profile there is now (provider_side.rs) -> {ok, now} or {ok: false, why}
//!   POST /provider/ask      {op, args, background}: a question for the provider -> {ok, slot}, {down} or {failed, paused}
//!   POST /provider/download {id, series, isSeries, cmd} or {path}: a portal's file (provider_downloads.rs) -> its bytes, with `x-portalcast-ending`; 404 {error}, 502 {error}
//!   (the last three: 404 when Node asks the provider itself)
//!   POST /lists/...   {...}: the provider's lists, when they are kept here (list_side.rs `Lists::answer`): a category, a series' episodes, a title taken out, a run by hand, a profile forgotten, the lists cleared -> {ok}, {down} or {failed, paused}; 404 when Node keeps them
//!   POST /titles/...  {...}: the titles of the catalog, when they are kept here (title_side.rs `TitleSide::answer`): one that is gone, a pass, a season's episodes to keep, a note that the version has to move -> {ok}; 500 {error}; 404 when Node keeps them
//!   POST /live/push         {room, event, data} or a list of them: for the apps' live connection (live_connection.rs) -> 204
//!   GET  /live/devices      -> {devices, logging, portalMetrics}
//!   (these two: 404 when Node holds the live connection itself)
//!   POST /home/want         {countries}: a Home Node makes needs the online lists (online_lists.rs) -> the message of /home/online; 404 when Node fetches them
//!   GET  /figures/health    whether the portal is there (admin_desk.rs)       -> {iptv, since, checkedAt}
//!   POST /figures/noted     {counts, portalAnsweredAt, portalFailedAt, touches}: what Node asked and streamed itself -> 204
//!   (these two: 404 when Node keeps the figures itself)
//!   GET  /notices           what only the owner can do, for the overview Node answers (notices.rs) -> [{id, what, toDo, since}]
//!   POST /notices/told      {provider, awaySince, keys, jobs}: all that Node alone knows for them now, in place of what it said before (src/services/ownerNotices.ts). A refused key is in it: never logged -> 204
//!   POST /failures/told     {ok, attempt, meta, status, error, host}: a stream Node serves itself played or failed (failure_rows.rs) -> 204; 404 when Node writes these rows
//!   POST /mail/send         {kind: "test", to} waits for the mail server -> {ok: true} or {ok: false, error}; {kind: "approved" | "approval", name, email} -> {ok: true} (mail.rs)
//!   /jobs/hello, /jobs/list, /jobs/turn, /jobs/done, /jobs/run   the nightly jobs and the one queue (jobs.rs)

use crate::access_log::AccessLog;
use crate::body::{self, Body};
use crate::security::{Event, Security};
use bytes::Bytes;
use http_body_util::{BodyExt, Full, Limited};
use hyper::body::Incoming;
use hyper::header::{self, HeaderValue};
use hyper::service::service_fn;
use hyper::{Method, Request, Response, StatusCode};
use hyper_util::rt::TokioIo;
use std::sync::Arc;
use tokio::sync::Notify;

const MAX_BODY: usize = 64 * 1024;
/// The answer stamp: a profile's title words alone can be over 100 KB (src/content/titleWords.ts MAX_PER_LIST), and one
/// refused would leave every answer here with what was so before.
const MAX_STAMP: usize = 2 * 1024 * 1024;
/// The online lists of Home (every country's Netflix Top 10 and TMDB lists).
const MAX_ONLINE: usize = 8 * 1024 * 1024;
/// What Node noted in a few seconds (src/services/figuresFromRust.ts sends 200 streams at most).
const MAX_NOTED: usize = 1024 * 1024;
/// A season's episodes, or a film's keyframes (title_side.rs).
const MAX_TITLES: usize = 8 * 1024 * 1024;
/// Every league's games (sports.rs).
const MAX_LEAGUES: usize = 48 * 1024 * 1024;

pub struct Control {
    pub security: Arc<Security>,
    pub token: HeaderValue,
    /// Woken when Node says a setting changed.
    pub settings_changed: Arc<Notify>,
    pub access_log: Arc<AccessLog>,
    pub database: std::path::PathBuf,
    pub accounts: Arc<crate::route_gate::Accounts>,
    pub stamps: Arc<crate::api::Stamps>,
    /// The online lists Home uses, as Node last sent them (home_facts.rs).
    pub online: Arc<crate::home_facts::OnlineSlot>,
    /// The leagues Sports uses, as Node last sent them.
    pub sports: Arc<crate::sports::Sports>,
    pub tokens: Arc<crate::stream_tokens::StreamTokens>,
    pub catalog: Arc<crate::catalog_route::Catalog>,
    /// The OpenSubtitles key built into the server, which only Node holds.
    pub built_in_key: Arc<std::sync::OnceLock<String>>,
    /// The provider, when it is asked from here.
    pub provider: Option<Arc<crate::provider_side::Side>>,
    /// The provider's lists, when they are kept here.
    pub lists: Option<Arc<crate::list_side::Lists>>,
    /// The titles, when they are kept here.
    pub titles: Option<Arc<crate::title_side::TitleSide>>,
    /// The apps' live connection, when it is held here.
    pub live_connection: Option<Arc<crate::live_connection::LiveConnection>>,
    /// The online lists of Home, when they are fetched here.
    pub online_lists: Option<Arc<crate::online_lists::OnlineLists>>,
    /// The nightly jobs, when they run here.
    pub jobs: Option<Arc<crate::jobs::Jobs>>,
    /// What streams did (stream_events.rs).
    pub events: Arc<crate::stream_events::StreamEvents>,
    /// Admin's figures, when they are kept here.
    pub figures: Option<Arc<crate::admin_desk::FiguresHere>>,
    pub notices: Arc<crate::notices::NoticesHere>,
}

/// Where Node reaches the control socket.
pub enum Listener {
    #[cfg(unix)]
    Unix(tokio::net::UnixListener),
    #[cfg(not(unix))]
    Tcp(tokio::net::TcpListener),
}

impl Listener {
    pub async fn serve(self, control: Arc<Control>) {
        loop {
            #[cfg(unix)]
            let stream = match &self {
                Listener::Unix(l) => l.accept().await.map(|(s, _)| s),
            };
            #[cfg(not(unix))]
            let stream = match &self {
                Listener::Tcp(l) => l.accept().await.map(|(s, _)| s),
            };
            let Ok(stream) = stream else {
                tokio::time::sleep(std::time::Duration::from_millis(50)).await;
                continue;
            };
            let control = control.clone();
            tokio::spawn(async move {
                let service = service_fn(move |request| {
                    let control = control.clone();
                    async move { Ok::<_, std::convert::Infallible>(handle(request, &control).await) }
                });
                let _ = hyper::server::conn::http1::Builder::new()
                    .serve_connection(TokioIo::new(stream), service)
                    .await;
            });
        }
    }
}

fn status(code: StatusCode) -> Response<Body> {
    let mut response = Response::new(body::empty());
    *response.status_mut() = code;
    response
}

fn json(value: &serde_json::Value) -> Response<Body> {
    json_text(value.to_string())
}

fn json_text(text: String) -> Response<Body> {
    let mut response = Response::new(
        Full::new(Bytes::from(text))
            .map_err(|never| match never {})
            .boxed_unsync(),
    );
    response.headers_mut().insert(
        header::CONTENT_TYPE,
        HeaderValue::from_static("application/json"),
    );
    response
}

fn text(value: &serde_json::Value, key: &str) -> Option<String> {
    value.get(key).and_then(|v| v.as_str()).map(String::from)
}

async fn read_json(request: Request<Incoming>) -> Option<serde_json::Value> {
    read_json_up_to(request, MAX_BODY).await
}

async fn read_json_up_to(request: Request<Incoming>, limit: usize) -> Option<serde_json::Value> {
    let bytes = Limited::new(request.into_body(), limit)
        .collect()
        .await
        .ok()?
        .to_bytes();
    serde_json::from_slice(&bytes).ok()
}

async fn handle(request: Request<Incoming>, control: &Control) -> Response<Body> {
    if request.headers().get("x-portalcast-front") != Some(&control.token) {
        return status(StatusCode::FORBIDDEN);
    }
    let security = &control.security;
    let method = request.method().clone();
    let path = request.uri().path().to_string();
    match (method, path.as_str()) {
        (Method::POST, "/security/event") => {
            let Some(v) = read_json(request).await else {
                return status(StatusCode::BAD_REQUEST);
            };
            let Some(kind) = text(&v, "kind") else {
                return status(StatusCode::BAD_REQUEST);
            };
            security.record(Event {
                kind,
                ip: text(&v, "ip").unwrap_or_default(),
                user_id: v.get("userId").and_then(|u| u.as_i64()),
                path: text(&v, "path"),
                detail: text(&v, "detail"),
                user_agent: text(&v, "userAgent"),
            });
            status(StatusCode::NO_CONTENT)
        }
        (Method::POST, "/security/ban") => {
            let Some(v) = read_json(request).await else {
                return status(StatusCode::BAD_REQUEST);
            };
            let (Some(ip), Some(reason), Some(ms)) = (
                text(&v, "ip"),
                text(&v, "reason"),
                v.get("ms").and_then(|m| m.as_f64()),
            ) else {
                return status(StatusCode::BAD_REQUEST);
            };
            security.ban(&ip, &reason, ms);
            status(StatusCode::NO_CONTENT)
        }
        (Method::POST, "/security/unban") => {
            let Some(ip) = read_json(request).await.and_then(|v| text(&v, "ip")) else {
                return status(StatusCode::BAD_REQUEST);
            };
            json(&serde_json::json!({ "had": security.unban(&ip) }))
        }
        (Method::GET, "/security/bans") => json(&security.list_bans()),
        (Method::GET, "/access-log") => {
            let mut response = Response::new(control.access_log.follow());
            response.headers_mut().insert(
                header::CONTENT_TYPE,
                HeaderValue::from_static("text/plain; charset=utf-8"),
            );
            response
        }
        (Method::POST, "/answers/stamp") => {
            let Some(stamp) = read_json_up_to(request, MAX_STAMP)
                .await
                .as_ref()
                .and_then(crate::api::Stamp::from_json)
            else {
                return status(StatusCode::BAD_REQUEST);
            };
            control.stamps.set(stamp);
            status(StatusCode::NO_CONTENT)
        }
        (Method::GET, "/catalog/held") => json(&control.catalog.held()),
        (Method::POST, "/cleanup/daily" | "/cleanup/pages" | "/cleanup/images") => {
            let path = request.uri().path().to_string();
            let Some(message) = read_json(request).await else {
                return status(StatusCode::BAD_REQUEST);
            };
            let database = control.database.clone();
            let done = tokio::task::spawn_blocking(move || {
                crate::cleanup::answer(&path, &message, &database)
            });
            match done.await {
                Ok(Some(Ok(summary))) => json(&serde_json::json!({ "summary": summary })),
                Ok(None) => status(StatusCode::BAD_REQUEST),
                failed => {
                    let error = match failed {
                        Ok(Some(Err(error))) => error,
                        _ => "the clean-up broke off".to_string(),
                    };
                    let mut response = json(&serde_json::json!({ "error": error }));
                    *response.status_mut() = StatusCode::INTERNAL_SERVER_ERROR;
                    response
                }
            }
        }
        (Method::POST, "/keys/subtitles") => {
            let message = read_json(request).await;
            let key = message
                .as_ref()
                .and_then(|m| m.get("openSubtitles")?.as_str());
            let Some(key) = key.filter(|key| !key.is_empty()) else {
                return status(StatusCode::BAD_REQUEST);
            };
            let _ = control.built_in_key.set(key.to_string());
            status(StatusCode::NO_CONTENT)
        }
        (Method::POST, "/tokens/put") => {
            match read_json_up_to(request, crate::stream_tokens::MAX_PUT)
                .await
                .and_then(|message| control.tokens.put(&message))
            {
                Some(answer) => json(&answer),
                None => status(StatusCode::BAD_REQUEST),
            }
        }
        (Method::POST, "/tokens/resolve") => {
            let now = crate::time::now_ms();
            match read_json(request)
                .await
                .and_then(|message| control.tokens.answer_resolve(&message, now))
            {
                Some(answer) => json(&answer),
                None => status(StatusCode::BAD_REQUEST),
            }
        }
        (Method::POST, "/tokens/end") => {
            let message = read_json(request).await.unwrap_or_default();
            let viewers = message["viewers"].as_array().map(|all| {
                let names = all.iter().filter_map(serde_json::Value::as_str);
                names.map(String::from).collect::<Vec<_>>()
            });
            let (Some(viewers), Some(at)) = (viewers, message["at"].as_u64()) else {
                return status(StatusCode::BAD_REQUEST);
            };
            control.tokens.end_viewer(&viewers, at);
            status(StatusCode::NO_CONTENT)
        }
        (Method::POST, "/sports/leagues") => {
            let Some(leagues) = read_json_up_to(request, MAX_LEAGUES)
                .await
                .as_ref()
                .and_then(crate::sports::Leagues::from_json)
            else {
                return status(StatusCode::BAD_REQUEST);
            };
            control.sports.set(leagues);
            status(StatusCode::NO_CONTENT)
        }
        (Method::POST, "/home/online") => {
            let Some(online) = read_json_up_to(request, MAX_ONLINE)
                .await
                .as_ref()
                .and_then(crate::home_facts::Online::from_json)
            else {
                return status(StatusCode::BAD_REQUEST);
            };
            control.online.set(online);
            status(StatusCode::NO_CONTENT)
        }
        (Method::POST, "/home/want") => {
            let Some(lists) = &control.online_lists else {
                return status(StatusCode::NOT_FOUND);
            };
            let Some(message) = read_json(request).await else {
                return status(StatusCode::BAD_REQUEST);
            };
            let countries = message["countries"].as_array();
            let countries: Vec<String> = countries
                .into_iter()
                .flatten()
                .filter_map(|country| country.as_str().map(String::from))
                .collect();
            lists.want(&countries).await;
            json(&lists.message_now())
        }
        (Method::POST, "/accounts/forget") => {
            let Some(id) = read_json(request)
                .await
                .and_then(|v| v.get("userId").and_then(serde_json::Value::as_i64))
            else {
                return status(StatusCode::BAD_REQUEST);
            };
            control.accounts.forget(id);
            if let Some(live) = control.live_connection.clone() {
                // Node waits for no look at the accounts.
                tokio::spawn(async move { live.recheck().await });
            }
            status(StatusCode::NO_CONTENT)
        }
        (Method::POST, "/live/push") => {
            let Some(live) = &control.live_connection else {
                return status(StatusCode::NOT_FOUND);
            };
            // Its bytes: what is passed on stays as Node wrote it.
            let message = Limited::new(request.into_body(), crate::live_connection::MAX_PUSH)
                .collect()
                .await;
            if message.is_ok_and(|message| live.push(&message.to_bytes())) {
                status(StatusCode::NO_CONTENT)
            } else {
                status(StatusCode::BAD_REQUEST)
            }
        }
        (method, path) if path.starts_with("/jobs/") => {
            let message = if method == Method::POST {
                read_json(request).await
            } else {
                Some(serde_json::Value::Null)
            };
            let Some(message) = message else {
                return status(StatusCode::BAD_REQUEST);
            };
            // Awaited here, on the connection's own task: a turn asked for ends when Node hangs up.
            let jobs = control.jobs.as_ref();
            match crate::jobs::answer(jobs, method.as_str(), path, &message).await {
                Some((code, answer)) => {
                    let mut response = json(&answer);
                    *response.status_mut() =
                        StatusCode::from_u16(code).unwrap_or(StatusCode::INTERNAL_SERVER_ERROR);
                    response
                }
                None => status(StatusCode::BAD_REQUEST),
            }
        }
        (Method::GET, "/live/devices") => match &control.live_connection {
            Some(live) => json(&live.devices()),
            None => status(StatusCode::NOT_FOUND),
        },
        (Method::POST, "/db/backup") => {
            let Some(v) = read_json(request).await else {
                return status(StatusCode::BAD_REQUEST);
            };
            let (Some(folder), Some(keep), Some(day)) = (
                text(&v, "folder"),
                v.get("keep").and_then(serde_json::Value::as_f64),
                text(&v, "day"),
            ) else {
                return status(StatusCode::BAD_REQUEST);
            };
            let database = control.database.clone();
            let keep = Some(if keep > 0.0 { keep as usize } else { 0 });
            let done = tokio::task::spawn_blocking(move || {
                crate::backup::run(&database, std::path::Path::new(&folder), keep, &day)
            })
            .await;
            match done {
                Ok(Ok(summary)) => json(&serde_json::json!({ "summary": summary })),
                Ok(Err(error)) => {
                    let mut response = json(&serde_json::json!({ "error": error }));
                    *response.status_mut() = StatusCode::INTERNAL_SERVER_ERROR;
                    response
                }
                Err(_) => status(StatusCode::INTERNAL_SERVER_ERROR),
            }
        }
        (Method::POST, "/provider/switch") => {
            let Some(side) = &control.provider else {
                return status(StatusCode::NOT_FOUND);
            };
            let Some(mut asked) = read_json(request).await else {
                return status(StatusCode::BAD_REQUEST);
            };
            let by_hand = asked["reason"] == "admin";
            let is_direct = asked["direct"] == true;
            let defaults = asked["defaults"].take();
            if let Some(lists) = control.lists.as_ref().filter(|_| by_hand) {
                lists.switched();
            }
            match side.switch(by_hand, defaults, is_direct).await {
                Ok(now) => {
                    let now = format!("{now:?}").to_lowercase();
                    json(&serde_json::json!({ "ok": true, "now": now }))
                }
                Err(why) => json(&serde_json::json!({ "ok": false, "why": why })),
            }
        }
        (Method::POST, "/names/forget") => {
            let Some(asked) = read_json(request).await else {
                return status(StatusCode::BAD_REQUEST);
            };
            let addresses = asked["addresses"].as_array();
            for address in addresses.into_iter().flatten().filter_map(|a| a.as_str()) {
                crate::upstream::forget_public_name(address);
            }
            status(StatusCode::NO_CONTENT)
        }
        (Method::POST, "/provider/ask") => {
            let Some(side) = &control.provider else {
                return status(StatusCode::NOT_FOUND);
            };
            let Some(asked) = read_json(request).await else {
                return status(StatusCode::BAD_REQUEST);
            };
            json_text(side.answer(&asked).await)
        }
        (Method::POST, "/provider/download") => {
            let Some(side) = &control.provider else {
                return status(StatusCode::NOT_FOUND);
            };
            let Some(asked) = read_json(request).await else {
                return status(StatusCode::BAD_REQUEST);
            };
            let (code, why) = match side.download(&asked).await {
                Ok(Some(file)) => return file,
                Ok(None) => (StatusCode::NOT_FOUND, "no such file".to_string()),
                Err(why) => (StatusCode::BAD_GATEWAY, why),
            };
            let mut response = json(&serde_json::json!({ "error": why }));
            *response.status_mut() = code;
            response
        }
        (Method::POST, path) if path.starts_with("/lists/") => {
            let Some(lists) = &control.lists else {
                return status(StatusCode::NOT_FOUND);
            };
            let Some(message) = read_json(request).await else {
                return status(StatusCode::BAD_REQUEST);
            };
            match lists.answer(path, &message).await {
                Some(Ok(answer)) => json_text(answer),
                Some(Err(why)) => {
                    let mut response = json(&serde_json::json!({ "error": why }));
                    *response.status_mut() = StatusCode::INTERNAL_SERVER_ERROR;
                    response
                }
                None => status(StatusCode::NOT_FOUND),
            }
        }
        (Method::POST, path) if path.starts_with("/titles/") => {
            let Some(titles) = &control.titles else {
                return status(StatusCode::NOT_FOUND);
            };
            let path = path.to_string();
            let Some(message) = read_json_up_to(request, MAX_TITLES).await else {
                return status(StatusCode::BAD_REQUEST);
            };
            match titles.answer(&path, &message).await {
                Some(Ok(answer)) => json_text(answer),
                Some(Err(why)) => {
                    let mut response = json(&serde_json::json!({ "error": why }));
                    *response.status_mut() = StatusCode::INTERNAL_SERVER_ERROR;
                    response
                }
                None => status(StatusCode::NOT_FOUND),
            }
        }
        (Method::GET, "/figures/health") => match &control.figures {
            Some(figures) => json(&figures.health()),
            None => status(StatusCode::NOT_FOUND),
        },
        (Method::POST, "/figures/noted") => {
            let Some(figures) = &control.figures else {
                return status(StatusCode::NOT_FOUND);
            };
            let Some(message) = read_json_up_to(request, MAX_NOTED).await else {
                return status(StatusCode::BAD_REQUEST);
            };
            figures.noted(&message);
            status(StatusCode::NO_CONTENT)
        }
        (Method::GET, "/notices") => json(&control.notices.shown().into()),
        (Method::POST, "/notices/told") => {
            let Some(message) = read_json(request).await else {
                return status(StatusCode::BAD_REQUEST);
            };
            control.notices.told(&message);
            status(StatusCode::NO_CONTENT)
        }
        (Method::POST, "/failures/told") => {
            if control.events.rows.get().is_none() {
                return status(StatusCode::NOT_FOUND);
            }
            let Some(result) = read_json(request).await else {
                return status(StatusCode::BAD_REQUEST);
            };
            if control.events.told_by_node(result, crate::time::now_ms()) {
                status(StatusCode::NO_CONTENT)
            } else {
                status(StatusCode::BAD_REQUEST)
            }
        }
        (Method::POST, "/mail/send") => {
            let Some(message) = read_json(request).await else {
                return status(StatusCode::BAD_REQUEST);
            };
            match crate::mail::control(&message, &security.settings()).await {
                Some(answer) => json(&answer),
                None => status(StatusCode::BAD_REQUEST),
            }
        }
        (Method::POST, "/settings/changed") => {
            control.settings_changed.notify_one();
            status(StatusCode::NO_CONTENT)
        }
        _ => status(StatusCode::NOT_FOUND),
    }
}
