//! The front door's answers to viewers that need more than a line: streams, files, pictures, Sports, titles, links,
//! channels and the guide. Each gathers what its area reads and hands the request over; front.rs decides which.

use super::*;

/// The answer stamp for a route open to everyone: a signed-in caller's carries their Home version.
fn open_stamp(
    parts: &hyper::http::request::Parts,
    state: &State,
) -> Result<crate::api::Stamp, &'static str> {
    let stamp = state.stamps.envelope().ok_or("no_stamp")?;
    let secret = state.secret.get().ok_or("no_secret")?;
    let user = parts
        .headers
        .get(header::AUTHORIZATION)
        .and_then(|v| v.to_str().ok())
        .and_then(|a| secret.check_bearer(Some(a), crate::time::now_ms() / 1000))
        .and_then(|user| user.get("userId")?.as_i64());
    Ok(stamp.for_viewer(user.map(|id| id.to_string()).as_deref()))
}

/// What of the provider a request is for.
pub(super) enum FromProvider<'a> {
    /// A stream passed on (stream_relay.rs).
    Relays(&'a Arc<crate::stream_relay::Relays>),
    /// A channel (live.rs).
    Live(&'a Arc<crate::stream_relay::Relays>, &'a crate::live::Live),
    /// A file to keep (downloads.rs).
    Download(&'a crate::downloads::Downloads),
}

/// A film, a channel or a file from the provider. Err: why it is left to Node.
pub(super) async fn relay_answer(
    parts: &hyper::http::request::Parts,
    state: &State,
    from: FromProvider<'_>,
    peer: IpAddr,
    seen: &Seen,
) -> Result<Response<Body>, &'static str> {
    let stamp = open_stamp(parts, state)?;
    let facts = stamp.upstream.clone().ok_or("no_stamp")?;
    let is_portal = stamp.is_portal.ok_or("no_stamp")?;
    let settings = state.security.settings();
    let peer = peer.to_string();
    let proto = parts
        .headers
        .get("x-forwarded-proto")
        .and_then(|v| v.to_str().ok());
    let ctx = crate::stream_relay::Ctx {
        request: crate::api::Asked {
            method: &parts.method,
            headers: &parts.headers,
            secure: state.security.secure_request(&peer, proto),
        },
        path: parts.uri.path(),
        query: parts.uri.query(),
        ip: &seen.ip,
        agent: seen.agent.as_deref(),
        // The live routes are no /api routes.
        stamp: (!matches!(from, FromProvider::Live(..))).then_some(&stamp),
        facts: &facts,
        direct_links: !is_portal,
        home_network: settings.flag("homeNetworkStreams"),
        retries: settings.number("apiRetries") as u32,
        timeout: Duration::from_millis(settings.number("apiTimeoutMs") as u64),
        tokens: &state.tokens,
        events: &state.events,
        access_log: &state.access_log,
    };
    let answered = match from {
        FromProvider::Relays(relays) => relays.answer(&ctx).await?,
        FromProvider::Download(downloads) => {
            downloads.answer(&ctx, state.provider.as_deref()).await?
        }
        FromProvider::Live(relays, live) => {
            // Without Node nobody sends an app to the provider: its streams go through the server, as without the
            // setting.
            let direct = settings.flag("allowDirectStreams") && state.calls.alone.is_none();
            if !is_portal {
                let answer: Sendable<_> = Box::pin(live.answer(relays, &ctx, direct));
                answer.await?
            } else if state.live_portal {
                let answer: Sendable<_> =
                    Box::pin(live.answer_portal(relays, &ctx, direct, &state.calls));
                answer.await?
            } else {
                return Err("portal");
            }
        }
    };
    if let Some(event) = answered.event {
        state.security.record(event);
    }
    Ok(answered.response)
}

/// What the routes to files open to everyone read: owned here, borrowed by their Ctx.
struct FilesCtx {
    stamp: crate::api::Stamp,
    facts: Arc<crate::upstream::Facts>,
    config: crate::local_files::Config,
    secure: bool,
}

impl FilesCtx {
    fn of(
        parts: &hyper::http::request::Parts,
        state: &State,
        peer: IpAddr,
    ) -> Result<FilesCtx, &'static str> {
        let stamp = open_stamp(parts, state)?;
        let peer = peer.to_string();
        let proto = parts
            .headers
            .get("x-forwarded-proto")
            .and_then(|v| v.to_str().ok());
        Ok(FilesCtx {
            facts: stamp.upstream.clone().ok_or("no_stamp")?,
            config: library_config(state),
            secure: state.security.secure_request(&peer, proto),
            stamp,
        })
    }

    fn ctx<'a>(
        &'a self,
        parts: &'a hyper::http::request::Parts,
        state: &'a State,
        seen: &'a Seen,
    ) -> Result<crate::local_files::Ctx<'a>, &'static str> {
        Ok(crate::local_files::Ctx {
            request: crate::api::Asked {
                method: &parts.method,
                headers: &parts.headers,
                secure: self.secure,
            },
            path: parts.uri.path(),
            query: parts.uri.query(),
            ip: &seen.ip,
            agent: seen.agent.as_deref(),
            stamp: Some(&self.stamp),
            facts: &self.facts,
            config: &self.config,
            secret: state.secret.get().ok_or("no_secret")?,
            tokens: &state.tokens,
            events: &state.events,
            access_log: &state.access_log,
        })
    }
}

/// A picture or a file of My Library (local_files.rs). Err: why it is left to Node.
pub(super) async fn library_answer(
    parts: &hyper::http::request::Parts,
    state: &State,
    library: &Arc<crate::local_files::Library>,
    peer: IpAddr,
    seen: &Seen,
) -> Result<Response<Body>, &'static str> {
    let files = FilesCtx::of(parts, state, peer)?;
    let answered = library.answer(&files.ctx(parts, state, seen)?).await?;
    if let Some(event) = answered.event {
        state.security.record(event);
    }
    Ok(answered.response)
}

/// The tracks inside a film, or one of them (subtitles.rs). Err: why it is left to Node.
pub(super) async fn media_answer(
    parts: &hyper::http::request::Parts,
    state: &State,
    subtitles: &Arc<crate::subtitles::Subtitles>,
    peer: IpAddr,
    seen: &Seen,
) -> Result<Response<Body>, &'static str> {
    let files = FilesCtx::of(parts, state, peer)?;
    let ctx = crate::subtitles::MediaCtx {
        files: files.ctx(parts, state, seen)?,
        home_network: state.security.settings().flag("homeNetworkStreams"),
    };
    let answered = subtitles.media(&ctx).await?;
    if let Some(event) = answered.event {
        state.security.record(event);
    }
    Ok(answered.response)
}

/// A search for subtitles, one of its files, or one that was kept on (subtitles.rs). Err: why it is
/// left to Node.
#[allow(clippy::too_many_arguments)]
pub(super) async fn subtitle_answer(
    parts: &hyper::http::request::Parts,
    state: &State,
    subtitles: &Arc<crate::subtitles::Subtitles>,
    peer: IpAddr,
    seen: &Seen,
    user: &serde_json::Value,
    asked: crate::subtitles::Asked,
    body: &bytes::Bytes,
) -> Result<Response<Body>, &'static str> {
    use crate::subtitle_search::{ServerKey, ServerKeys};
    let id = user.get("userId").and_then(serde_json::Value::as_i64);
    let id = id.ok_or("odd_value")?;
    let viewer = crate::channel_list::viewer_label(user).ok_or("odd_value")?;
    let stamp = state.stamps.get().ok_or("no_stamp")?;
    let stamp = stamp.for_viewer(Some(&id.to_string()));
    let settings = state.security.settings();
    let in_node = stamp.small.as_ref().ok_or("no_stamp")?.server_keys;
    let own = settings.text("openSubtitlesKey");
    let built_in = state.built_in_key.get().map_or("", String::as_str);
    let keys = ServerKeys {
        open_subtitles: ServerKey::of(
            if own.is_empty() { built_in } else { own },
            in_node.open_subtitles,
        ),
        subdl: ServerKey::of(settings.text("subdlKey"), in_node.subdl),
    };
    let proto = parts
        .headers
        .get("x-forwarded-proto")
        .and_then(|v| v.to_str().ok());
    let ctx = crate::subtitles::Ctx {
        request: crate::api::Asked {
            method: &parts.method,
            headers: &parts.headers,
            secure: state.security.secure_request(&peer.to_string(), proto),
        },
        path: parts.uri.path(),
        query: parts.uri.query(),
        ip: &seen.ip,
        agent: seen.agent.as_deref(),
        facts: stamp.upstream.as_deref().ok_or("no_stamp")?,
        stamp: &stamp,
        config: &library_config(state),
        home_network: settings.flag("homeNetworkStreams"),
        secret: state.secret.get().ok_or("no_secret")?,
        tokens: &state.tokens,
        server_keys: keys,
        user: id,
        viewer: &viewer,
    };
    let answered = subtitles.answer(asked, body, &ctx).await?;
    if let Some(event) = answered.event {
        state.security.record(event);
    }
    Ok(answered.response)
}

pub(super) fn library_config(state: &State) -> crate::local_files::Config {
    let settings = state.security.settings();
    crate::local_files::Config::read(&settings, &crate::db::database_path())
}

/// A picture, from the cache or fetched (image_relay.rs). Err: why it is left to Node.
pub(super) async fn image_answer(
    parts: &hyper::http::request::Parts,
    state: &State,
    peer: IpAddr,
    seen: &Seen,
    asked: &crate::image_relay::Asked,
) -> Result<Response<Body>, &'static str> {
    let stamp = open_stamp(parts, state)?;
    let facts = stamp.upstream.clone().ok_or("no_stamp")?;
    let secret = state.secret.get().ok_or("no_secret")?;
    let settings = state.security.settings();
    let database = crate::db::database_path();
    let proto = parts
        .headers
        .get("x-forwarded-proto")
        .and_then(|v| v.to_str().ok());
    let ctx = crate::image_relay::Ctx {
        request: crate::api::Asked {
            method: &parts.method,
            headers: &parts.headers,
            secure: state.security.secure_request(&peer.to_string(), proto),
        },
        stamp: Some(&stamp),
        facts,
        secret,
        cache_on: settings.number("imageCacheGb") > 0.0,
        folder: settings.text("imageCacheFolder"),
        database: &database,
    };
    let answered = state.images.answer(asked, &ctx).await?;
    if let Some((kind, detail)) = answered.event {
        state.security.record(crate::security::Event {
            kind: kind.into(),
            ip: seen.ip.clone(),
            user_id: None,
            path: Some(seen.path.clone()),
            detail: Some(detail.into()),
            user_agent: seen.agent.clone(),
        });
    }
    Ok(answered.response)
}

/// What a Sports request asks.
pub(super) enum SportsAsked {
    Games(i64),
    Leagues,
}

impl SportsAsked {
    pub(super) fn read(parts: &hyper::http::request::Parts) -> Option<SportsAsked> {
        if parts.method != hyper::Method::GET {
            return None;
        }
        let (path, query) = (parts.uri.path(), parts.uri.query());
        if path == "/api/v2/sports/leagues" {
            return query.is_none().then_some(SportsAsked::Leagues);
        }
        crate::sports::Asked::read(path, query).map(|a| SportsAsked::Games(a.days))
    }
}

/// Sports, from the leagues Node sent and the guide here. The first answer of an hour matches games
/// to the whole guide, so it runs on a blocking thread. None: left to Node.
pub(super) async fn sports_answer(
    parts: &hyper::http::request::Parts,
    state: &State,
    peer: IpAddr,
    user: i64,
    asked: SportsAsked,
) -> Option<Response<Body>> {
    let stamp = state.stamps.get()?.for_viewer(Some(&user.to_string()));
    let (guides, catalog) = (state.guides.clone(), state.catalog.clone());
    let (sports, calls) = (state.sports.clone(), state.calls.clone());
    let fetched = state.fetched.clone();
    let runtime = tokio::runtime::Handle::current();
    let (json, cache_control) = tokio::task::spawn_blocking(move || {
        let conn = catalog.open().ok()?;
        let preferences: Option<String> = conn
            .query_row("SELECT preferences FROM users WHERE id = ?1", [user], |r| {
                r.get(0)
            })
            .or_else(|e| match e {
                rusqlite::Error::QueryReturnedNoRows => Ok(None),
                e => Err(e),
            })
            .ok()?;
        let chosen = crate::sports_leagues::viewer_choice(preferences.as_deref())?;
        let SportsAsked::Games(days) = asked else {
            return Some((sports.leagues_answer(chosen.as_deref())?, None));
        };
        let now_ms = crate::time::now_ms();
        let guide = match guides.current(&conn, now_ms) {
            crate::guide::Current::Ready(guide) => Some(guide),
            crate::guide::Current::Absent => None,
            crate::guide::Current::Left => return None,
        };
        let (chosen, guide) = (chosen.as_deref(), guide.as_deref());
        let now_ms = i64::try_from(now_ms).ok()?;
        let outcome = match &fetched {
            Some(here) => {
                runtime.block_on(sports.answer(days, chosen, guide, &here.sports, now_ms))
            }
            None => runtime.block_on(sports.answer(days, chosen, guide, &calls, now_ms)),
        }?;
        Some((outcome.json, Some(outcome.cache_control)))
    })
    .await
    .ok()??;
    let proto = parts
        .headers
        .get("x-forwarded-proto")
        .and_then(|v| v.to_str().ok());
    let request = crate::api::Asked {
        method: &parts.method,
        headers: &parts.headers,
        secure: state.security.secure_request(&peer.to_string(), proto),
    };
    let mut response = crate::api::answer(&request, Some(&stamp), StatusCode::OK, json);
    if let Some(value) = cache_control {
        response
            .headers_mut()
            .insert(header::CACHE_CONTROL, HeaderValue::from_static(value));
    }
    Some(response)
}

/// An opened title's request, when it is not one of My Library's (catalog_route.rs reads those).
pub(super) fn title_asked(parts: &hyper::http::request::Parts) -> Option<crate::title_open::Asked> {
    let (path, query) = (parts.uri.path(), parts.uri.query());
    if parts.method != hyper::Method::GET
        // hapi cuts ranges itself.
        || portalcast_base::rust_switch::leaves_part(&parts.headers)
        || crate::catalog_route::Asked::read(path, query).is_some()
    {
        return None;
    }
    crate::title_open::Asked::read(path, query)
}

/// A title's files, seasons or episodes (title_open.rs). Err: why it is left to Node.
pub(super) async fn title_answer(
    parts: &hyper::http::request::Parts,
    state: &State,
    titles: &Arc<crate::title_open::Titles>,
    peer: IpAddr,
    user: Option<i64>,
    asked: &crate::title_open::Asked,
) -> Result<Response<Body>, &'static str> {
    let stamp = state.stamps.get().ok_or("no_stamp")?;
    let settings = state.security.settings();
    let origin = crate::catalog_route::origin(settings.text("publicBaseUrl"), &parts.headers)
        .ok_or("odd_header")?;
    let ctx = crate::title_open::Ctx {
        origin,
        secret: state.secret.get().ok_or("no_secret")?.clone(),
        image_cache: settings.number("imageCacheGb") > 0.0,
        title_words: stamp.title_words.clone().ok_or("no_stamp")?,
        is_portal: stamp.is_portal.ok_or("no_stamp")?,
    };
    let door = Arc::new(state.calls.door());
    let outcome = titles
        .answer(asked.clone(), ctx, door, state.calls.clone())
        .await?;
    // Read after the answer: it carries the versions as they are now.
    let user = user.map(|id| id.to_string());
    let stamp = state.stamps.get().map(|s| s.for_viewer(user.as_deref()));
    let proto = parts
        .headers
        .get("x-forwarded-proto")
        .and_then(|v| v.to_str().ok());
    let request = crate::api::Asked {
        method: &parts.method,
        headers: &parts.headers,
        secure: state.security.secure_request(&peer.to_string(), proto),
    };
    if outcome.status != StatusCode::OK {
        return Ok(crate::api::answer(
            &request,
            stamp.as_ref(),
            outcome.status,
            outcome.json,
        ));
    }
    let seconds = CACHED.iter().find(|(path, _)| *path == parts.uri.path());
    let keep = crate::api::Keep::Seconds(seconds.map_or(60, |(_, n)| *n));
    Ok(crate::api::cached(
        &request,
        stamp.as_ref(),
        outcome.json,
        keep,
    ))
}

/// The link to a film or an episode (play_link.rs). Err: why it is left to Node.
pub(super) async fn link_answer(
    parts: &hyper::http::request::Parts,
    state: &State,
    links: &Arc<crate::play_link::PlayLinks>,
    peer: IpAddr,
    user: &serde_json::Value,
) -> Result<Response<Body>, &'static str> {
    let asked = crate::play_link::Asked::read(parts.uri.path(), parts.uri.query())?;
    let id = user.get("userId").and_then(serde_json::Value::as_i64);
    let id = id.ok_or("odd_value")?;
    let viewer = crate::channel_list::viewer_label(user).ok_or("odd_value")?;
    let stamp = state.stamps.get().ok_or("no_stamp")?;
    let stamp = stamp.for_viewer(Some(&id.to_string()));
    let secret = state.secret.get().ok_or("no_secret")?;
    let proto = parts
        .headers
        .get("x-forwarded-proto")
        .and_then(|v| v.to_str().ok());
    let request = crate::api::Asked {
        method: &parts.method,
        headers: &parts.headers,
        secure: state.security.secure_request(&peer.to_string(), proto),
    };
    if let (Some(file), Some(library)) = (asked.local_file(), &state.library) {
        let settings = state.security.settings();
        let origin = crate::catalog_route::origin(settings.text("publicBaseUrl"), &parts.headers)
            .ok_or("odd_header")?;
        let ctx = crate::local_files::LinkCtx {
            request,
            stamp: Some(&stamp),
            facts: stamp.upstream.as_deref().ok_or("no_stamp")?,
            config: &library_config(state),
            secret,
            tokens: &state.tokens,
            links_work: state.tokens.node_takes_part(),
            viewer: &viewer,
            user: id,
            origin: &origin,
        };
        return library.play_link(&file, &ctx).await;
    }
    let ctx = crate::play_link::Ctx {
        viewer: &viewer,
        secret,
        links_work: state.tokens.node_takes_part(),
    };
    let door = state.calls.door();
    links
        .answer(asked, &request, &stamp, &ctx, &state.tokens, &door)
        .await
}

/// The Live TV list, made on a blocking thread. Err: why it is left to Node.
pub(super) async fn channels_answer(
    parts: &hyper::http::request::Parts,
    state: &State,
    channels: &Arc<crate::channel_list::Channels>,
    peer: IpAddr,
    user: &serde_json::Value,
    seen: &Seen,
) -> Result<Response<Body>, &'static str> {
    let id = user.get("userId").and_then(serde_json::Value::as_i64);
    let id = id.ok_or("odd_value")?.to_string();
    let viewer = crate::channel_list::viewer_label(user).ok_or("odd_value")?;
    let stamp = state.stamps.get().ok_or("no_stamp")?.for_viewer(Some(&id));
    let secret = state.secret.get().ok_or("no_secret")?.clone();
    let settings = state.security.settings();
    let origin = crate::catalog_route::origin(settings.text("publicBaseUrl"), &parts.headers)
        .ok_or("odd_header")?;
    let image_cache = settings.number("imageCacheGb") > 0.0;
    let proto = parts
        .headers
        .get("x-forwarded-proto")
        .and_then(|v| v.to_str().ok());
    let secure = state.security.secure_request(&peer.to_string(), proto);
    let (method, headers) = (parts.method.clone(), parts.headers.clone());
    let (channels, tokens, ip) = (channels.clone(), state.tokens.clone(), seen.ip.clone());
    tokio::task::spawn_blocking(move || {
        let ctx = crate::channel_list::Ctx {
            viewer: &viewer,
            ip: &ip,
            origin: &origin,
            secret: &secret,
            image_cache,
            is_portal: stamp.is_portal.ok_or("no_stamp")?,
            context_path: stamp.context_path.as_deref().ok_or("no_stamp")?,
            groups: stamp.channel_groups.as_deref().ok_or("no_stamp")?,
            upstream: stamp.upstream.as_deref().ok_or("no_stamp")?,
            links_work: tokens.node_takes_part(),
            now_ms: crate::time::now_ms(),
        };
        let request = crate::api::Asked {
            method: &method,
            headers: &headers,
            secure,
        };
        match channels.answer(&request, Some(&stamp), &ctx, &tokens) {
            // An install without channels, as channels.ts: to the refresh.
            Err("no_channels") => {
                let place = "/api/v2/refresh-channels";
                Ok(crate::api::moved(&request, Some(&stamp), place))
            }
            made => made,
        }
    })
    .await
    .map_err(|_| "failed")?
}

/// The TV guide's answer, made on a blocking thread and a connection of its own: a new guide takes
/// a while to read. None: left to Node.
pub(super) async fn guide_answer(
    parts: &hyper::http::request::Parts,
    state: &State,
    peer: IpAddr,
    user: i64,
    asked: crate::guide::Asked,
) -> Option<Response<Body>> {
    let stamp = state.stamps.get()?.for_viewer(Some(&user.to_string()));
    let proto = parts
        .headers
        .get("x-forwarded-proto")
        .and_then(|v| v.to_str().ok());
    let secure = state.security.secure_request(&peer.to_string(), proto);
    let (method, headers) = (parts.method.clone(), parts.headers.clone());
    let (guides, catalog) = (state.guides.clone(), state.catalog.clone());
    tokio::task::spawn_blocking(move || {
        let conn = catalog.open().ok()?;
        let request = crate::api::Asked {
            method: &method,
            headers: &headers,
            secure,
        };
        guides.answer(&conn, &asked, &request, Some(&stamp), crate::time::now_ms())
    })
    .await
    .ok()?
}
