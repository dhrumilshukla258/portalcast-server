# Portalcast Server: Feature Reference

---

## Contents

1. [Environment Variables](#environment-variables)
2. [Provider Types](#provider-types)
3. [Portal Type Auto-Detection](#portal-type-auto-detection)
4. [Cache Warming](#cache-warming)
5. [Where the area docs are](#where-the-area-docs-are)
6. [Live Stream Proxy](#live-stream-proxy)
7. [Reverse Proxy & Public URLs](#reverse-proxy--public-urls)
8. [TMDB Integration](#tmdb-integration)
9. [Authentication](#authentication)
10. [Search](#search)
11. [API Reference](#api-reference)

> **Who answers.** Most viewer routes are answered by the Rust front door (`rust/src/`); Node keeps the provider session, enrichment, jobs, admin and the ways back. The current list is `docs/rust-server-plan.md` "Where it stands"; this file does not repeat it.

> **Clients.** Every client (the web UI in `public/`, the TV apps) logs in through the server's own user system and talks to `/api/v2/*`. Third-party IPTV players are not supported ([[skill-xtream-provider]]).

---

## Environment Variables

### Portal (Stalker)

Neither provider needs environment variables. Both Stalker and Xtream config (hostname/port/mac/path/stb-type for Stalker; host/username/password for Xtream) are stored per-profile as JSON in `ConfigProfile.config` (`src/models/ConfigProfile.ts`) and set entirely through the browser UI's profile form (`POST`/`PUT /api/profiles`, see [[skill-profiles-epg]]). Switching or editing the active profile calls `serverManager.reloadConfig()`; no restart.

The `STALKER_*` env vars below only pre-fill the *default* values shown when creating a brand-new profile (`ConfigDefault` in `src/config/server.ts`) — they have no effect on an existing profile's stored config.

| Variable | Default | Description |
|----------|---------|-------------|
| `STALKER_HOST` | — | Portal hostname |
| `STALKER_PORT` | `80` | Portal port |
| `STALKER_HTTPS` | `false` | Use HTTPS for portal connection |
| `STALKER_PATH` | `stalker_portal` | Context path |
| `STALKER_MAC` | `00:1A:79:00:00:00` | MAC address for STB emulation |
| `STALKER_STB` | `MAG254` | STB type |

Every variable below except the server-start ones (`PORT`, `TLS_*`, `SQLITE_DB_PATH`, `JWT_SECRET`, `ADMIN_PASSWORD`, `NODE_ENV`, `UV_THREADPOOL_SIZE`) can also be set in **Admin › Settings**, which wins over the environment ([[skill-settings]]). The registry in `src/config/settings.ts` is the full list with defaults (also SMTP, OMDb, Jellyfin, allowed origins, chart country); the tables below cover the common ones.

### Server

| Variable | Default | Description |
|----------|---------|-------------|
| `PORT` | `3000` | Listen port |
| `NODE_ENV` | — | `production`/`development` etc. |
| `LOG_LEVEL` | `info` | `debug`, `info`, `warn`, `error` |
| `JWT_SECRET` | generated | Optional. Signs logins and encrypts saved secrets; when unset, a key is generated once into the data folder (`secret.key`). See [[skill-settings]] |
| `ADMIN_EMAIL` | — | Email address mapped to the admin account |
| `ADMIN_PASSWORD` | — | Admin password. With no admin account and none set, the server is in first-start setup mode ([[skill-settings]]) |
| `PUBLIC_BASE_URL` | — | Hard override for all generated URLs (e.g. `https://iptv.example.com`). If unset, URLs are derived per-request from `X-Forwarded-*` headers or the request host |
| `STREAM_IDLE_TIMEOUT_MS` | `60000` | How long a stream session can go quiet (no request) before the admin "active streams" view drops it — see [[skill-stream-tokens]] |
| `GOOGLE_CLIENT_ID` | — | Google OAuth client ID — enables Google sign-in for users and TV pairing |
| `TLS_CERT_PATH` | — | TLS certificate path, PEM with the whole chain (with `TLS_KEY_PATH`: HTTPS on the server's own port) |
| `TLS_KEY_PATH` | — | TLS key path, PEM without a password |
| `PORTALCAST_TLS` | — | `rust`: the Rust server answers over HTTPS and Node stays behind it. A renewed certificate is then taken within a minute, without a restart; a file that is missing or cannot be used ends the start. Unset: Node serves HTTPS alone. Without Node (`PORTALCAST_ALONE=1`) always as `rust` |
| `HTTP_PROXY`, `HTTPS_PROXY`, `ALL_PROXY` | — | Outbound proxy for http and https addresses, `http://user:password@host:port` or `https://...`. Jellyfin, M3U playlists and the provider's images go through it only with `NODE_USE_ENV_PROXY=1`; mail never does |
| `PORTALCAST_PROXY_RESOLVES` | — | With an outbound proxy this server looks names up and checks them itself, and has the proxy connect (`CONNECT`) to the checked address, for http too. A name without an address here is refused (not the provider's own host and its guide's). `1`, for a server without a name server or a proxy that allows `CONNECT` to port 443 only: names without an address here are left to the proxy, and http addresses go to it by name. The proxy's name server then decides where they lead, so keep the proxy from reaching your home network |
| `NO_PROXY` | — | What is reached without the proxy, separated by commas: `example.org`, `.example.org`, `*.example.org`, `host:8080`, `10.0.0.0/8`, `*` |
| `NODE_EXTRA_CA_CERTS` | — | A PEM file with certificates to trust besides the usual ones |

### Content

| Variable | Default | Description |
|----------|---------|-------------|
| `SERIES_FLAG` | `is_series` | Only matters for **mixed-content portals** — a single VOD endpoint returning both movies and series, split by this boolean-ish field (value `1` = series). Portals with a genuinely separate series endpoint are auto-detected (`portal_series_source` cache row) and don't use this at all — see [Provider Support](#provider-support) |
| `TMDB_API_READ_TOKEN` | — | TMDB read token for metadata enrichment |
| `OPENSUBTITLES_API_KEY` | — | Enables `/api/v2/subtitles/search` and `/download` (online subtitle search in the player). `searchSubtitles()` (`src/content/opensubtitles.ts`) checks this first and returns `[]` immediately if unset — logs a warning rather than failing loudly, so a missing key looks like "no subtitles found," not an error |
| `SUBDL_API_KEY` | — | Second subtitle source ([subdl.com](https://subdl.com), free key). Results from both sources are merged; users can also add their own keys in the app |

### Security

| Variable | Default | Description |
|----------|---------|-------------|
| `ADMIN_EMAILS` | — | Comma-separated extra admin emails (in addition to `ADMIN_EMAIL`). Whoever has one of these addresses is an admin at the next sign-in with Google: to take the role from somebody or to switch them off for good, take the address out here too |
| `TRUSTED_PROXIES` | — | `private` (any private/loopback address) or a list of proxy IPs/CIDRs. Lets the server see each viewer's real address for rate limits, the security log, automatic bans, the access log and "Now watching"; the proxy must send `X-Forwarded-For` (and `X-Forwarded-Proto`). Without it every viewer behind a proxy shares one address: five tries to sign in within five minutes, whoever makes them, and nobody else can until they are over; auto-bans stay off when that address is a private one. With `private`, devices at home or on a VPN that come through the proxy are told apart too (the last address in the header, which the proxy wrote), and are never banned; behind two proxies in a row they share the address of the first. The proxy's exact address is the strictest: with `private`, a device on the home network can name another address. Also in Admin › Settings |
| `SECURITY_BAN_AFTER` | `20` | Failures (bad sign-ins, rejected tokens, hostile requests…) within 15 min that ban an address |
| `SECURITY_BAN_MINUTES` | `60` | How long a ban lasts. Admin › Security lists events and bans and can lift them |
| `ALLOW_DIRECT_STREAMS` | `false` | Off: every live stream is relayed by the server, so the provider's addresses never reach a client. `true` lets a client that asks (TV app "Direct live streams") be redirected to the provider's CDN |
| `HOME_NETWORK_STREAMS` | `true` | Streams, guides and downloads may come from the home network even when the provider is public (a tuner in an online playlist). `false`: home addresses only from a provider that is itself at home. |

### Networking

| Variable | Default | Description |
|----------|---------|-------------|
| `API_TIMEOUT` | `5000` | HTTP request timeout (ms) |
| `API_RETRIES` | `3` | Retry attempts on failed requests (disabled for streams and aborted requests) |
| `PROVIDER_TIMEOUT` | `120000` | Timeout (ms) for portal upstream requests (Xtream + Stalker) |

### Rate Limiting

| Variable | Default | Description |
|----------|---------|-------------|
| `RATE_LIMIT_MAX` | `120` | Max requests per window per IP for public stream endpoints |
| `RATE_LIMIT_WINDOW_MS` | `60000` | Sliding window size (ms) for rate limiting |

Two independent per-IP buckets (`RATE_LIMIT_MAX` / `RATE_LIMIT_WINDOW_MS` apply to each): **live** (`/live.m3u8`, `/player/*`) and **vod** (`/api/media/*`), so a retry loop on one cannot 429 the other. Over the limit: `429`. A stricter limiter covers the credential-guessing auth endpoints (`ADMIN_LOGIN_RATE_LIMIT_MAX` / `_WINDOW_MS`, default 5 per 5 min): list and details in [[skill-auth-system]]. The limiters run in the Rust request gate (`rust/crates/net/src/security.rs`), with Node's `onRequest` in `src/server.ts` as the same rules for the way back.

### Circuit Breaker

| Variable | Default | Description |
|----------|---------|-------------|
| `CB_FAILURE_THRESHOLD` | `5` | Consecutive failures before circuit opens |
| `CB_FAILURE_WINDOW_MS` | `60000` | Window in which failures are counted (ms) |
| `CB_COOLDOWN_MS` | `30000` | Time circuit stays open before attempting half-open probe (ms) |

Both `XtreamClient` and `StalkerAPI` use a circuit breaker. Auth errors (401/403) and 429 (too many requests) do not count as failures — only network/timeout errors do.

| Variable | Default | Description |
|----------|---------|-------------|
| `PORTAL_BACKGROUND_GAP_MS` | `1000` | Pause between background portal requests (guide download, catalog warm, catch-up), sent one at a time. A 429 pauses them (Retry-After, else 1 min doubling to 30 min) and widens the pause until the portal answers again. Play links never wait |
| `EPG_FETCH_BATCH_DELAY_MS` | `500` | Extra pause after every 5 guide channels |
| `EPG_EMPTY_RECHECK_HOURS` | `72` | A channel without a guide at two refreshes in a row is asked again only after this many hours (on one large portal 80% of the channels have none). Admin's Refresh guide asks these too; `0` asks them every time |

---

## Provider Types

The server supports two backend provider types, switchable per-profile without restart.

### Stalker Portal

Connects to a Stalker Middleware portal using STB emulation (MAC address + token authentication). All portal API calls go through the Stalker `load.php` endpoint. The `stalkerApi` singleton manages token refresh, watchdog keep-alive, and request queuing.

**Configuration:** set via the browser UI's profile form, stored in `ConfigProfile.config`. `STALKER_HOST`, `STALKER_MAC`, etc. only seed the default values a new profile starts with — see [Environment Variables](#portal-stalker).

### Xtream Codes API

Connects to any Xtream Codes-compatible API (`player_api.php`). Credentials (host, port, username, password) are stored in the active `ConfigProfile` in the database and configured via the browser UI.

**VLC User-Agent** is sent on all Xtream requests to maximize compatibility with portal-side access controls.

**Stream URLs** for Xtream use `this.baseUrl` (the portal's own address) and detect the real container extension via `get_vod_info` / `get_series_info` before building the final URL — falling back to `.mp4` if unavailable.

### Switching providers

See [[skill-profiles-epg]] (profile switching).

---

## Portal Type Auto-Detection

Two portal layouts are supported and detected automatically on first series category warm:

**Type 1 — Mixed portal**
- Movies and series share the same VOD endpoint
- Items with `{SERIES_FLAG} == 1` are treated as series
- `SERIES_FLAG` defaults to `is_series`; override with the env var for portals using a different field name

**Type 2 — Native series portal**
- Separate `get_series` / `get_series_categories` API for series
- `get_vod_streams` returns only movies
- Separate category lists for each content type
- Detected and stored in cache as `portal_series_source = "native"`

Detection is automatic. The result is cached in `XtreamCache` under `portal_series_source`. To force re-detection, clear the Xtream cache or refresh series groups.

---

## Cache Warming

Content is cached in SQLite (`XtreamCache` table, 24-hour TTL) so the server never makes live portal calls during playback.

### Incremental warm (startup + every 24h)

`warmVodCache()` and `warmSeriesCache()` run in parallel:

1. Fetch portal pages until a known item is encountered
2. Only new items are inserted — no full reload
3. Genres are upserted based on actual content found
4. `cleanupGenres()` removes any genre entries with no cached content

`warmSeriesInfoCache()` runs independently after the series warm:
- Iterates every cached series and pre-fetches all seasons/episodes
- 500ms throttle between series to avoid portal hammering
- Records each episode's series in the `episode_index` table (see [[skill-storage]])

### Full catchup scan

`POST /api/v2/catchup-scan` — reconciles local XtreamCache against portal totals per genre:

- **diff > 0** (portal has more): incremental scan from page 1, tracking `balance = new items found`; stops when `balance >= diff`. Deletions detected in scanned pages are also removed.
- **diff < 0** (portal has fewer): scans ALL portal pages; builds a complete portal ID set; removes local items absent from portal; also picks up newly added items.
- **diff = 0**: skip (already in sync).

Use after a long offline period to fill gaps the incremental warm misses (it stops at the first known item). Manually triggering it this way scans the **whole catalog**, no throttle, and — on its own — only reconciles the `XtreamCache` list cache (`vod_streams_*`/`series_list_*`); it never touches `ContentMeta`, the Discover tag tables, or `UserProgress` (see [[skill-content-lifecycle]] for the layer that does). That layer reuses this function automatically, scoped down.

### Stale content sweep

`sweepStaleContent()` runs on the same 24 h interval and reuses `catchupScan` on a rotating slice of categories to hide titles the provider dropped. See [[skill-content-lifecycle]].

### Cache key patterns

| Key | Content |
|-----|---------|
| `vod_streams_{category_id}` | Movie list for a genre |
| `series_list_{category_id}` | Series list for a genre |
| `series_info_{series_id}` | Seasons and episodes (stored compressed over 2 KB, see [[skill-storage]]) |
| `episode_index` table | Episode id -> series, episode number |
| `portal_series_source` | `"native"` or `"mixed"` |

---

## Where the area docs are

One home per fact; this file does not repeat them.

| Area | Doc |
|---|---|
| Rename, hide, move, reorder categories and items (Content Manager, `GenreOverride`, `ContentOverride`) | [[skill-content-manager]] |
| EPG fetch, storage and serving; profiles and switching | [[skill-profiles-epg]] |
| Users, progress, preferences, real-time preference sync | [[skill-user-system]] |
| Login, tokens, device-code pairing, rate limits | [[skill-auth-system]] |
| Admin stats, streams, portal metrics, live feeds | [[skill-admin-dashboard]] |
| Settings, secrets, data folder, jobs, backups | [[skill-settings]] |

---

## Live Stream Proxy

Rust answers live channels of Xtream/M3U providers and Stalker portals (the portal session stays in Node), with `RUST_LEAVE` ways back; see `docs/rust-server-plan.md` "Where it stands".

### Client-aware mode selection (`/live.m3u8`)

The web UI requests live streams as `/live.m3u8?t={token}&id=...&proxy=1` — `t` is an opaque stream token minted server-side (see [[skill-stream-tokens]]), never a raw `cmd`. The server picks the delivery mode per client:

| Client | Behavior |
|--------|----------|
| Browser (`proxy=1`) | **Always proxied** — playlists rewritten to same-origin tokenized segment URLs. Browsers cannot follow redirects to the upstream portal (CORS / mixed content), so `proxy=1` overrides the profile's proxy setting |
| Smart TV (`Tizen`/`SMART-TV`/`WebOS` user-agent) | **Direct 302 redirect** to the resolved CDN URL — TV webviews are not CORS-bound and decode natively, so no server bandwidth is used |
| `proxy=0` | Forces a direct redirect regardless of config |
| No `proxy` param (IPTV players) | Follows the active profile's `proxy` setting |

### Xtream live streams (`LiveStreamService`)

Two modes controlled per-request via `proxy=0` query param (default is proxy-on based on server config):

**Proxy mode (default):**
- `liveStreamService` fetches the master HLS playlist from the portal, rewrites segment URLs to tokenized `/player/{token}.ts` paths, and caches the segment map
- Segments are served at `GET /player/{token}.ts` (`liveStreamService.getSegmentByResourceId`) — the token resolves to the real `cmd<_>seq` resourceId server-side, nothing about it is derivable from the URL itself
- VLC User-Agent is sent on all upstream HLS fetches
- Cache miss on a segment triggers a playlist refresh using the stored subpath

**Non-proxy mode:**
- `serverManager.getProvider().getChannelLink(cmd)` resolves the real CDN URL
- Client receives a `302` redirect directly to the stream

### Stalker live streams (HLS caching)

1. **Master playlist** — resolved from portal command via `cmdPlayerV2` and cached for 30 seconds
2. **Segment map** — `#EXT-X-MEDIA-SEQUENCE` number → relative URL, stored per stream
3. Segments served at `GET /player/{token}.ts` — an opaque per-segment token (see [[skill-stream-tokens]])
4. On 301/302/403, server auto-refreshes the master URL and updates the cached base URL
5. Concurrent requests for the same stream share a single upstream fetch (pending-promise deduplication)

### Catchup

`GET /live.m3u8?t={token}&start_time=...&end_time=...` passes timestamps to `cmdPlayerV2`, which forwards them to the portal's catchup endpoint. The token resolves to `cmd` server-side, same as any other `/live.m3u8` request.

---

## Reverse Proxy & Public URLs

The server can be reached simultaneously via LAN `ip:port` and an HTTPS domain behind a reverse proxy (Caddy, nginx, Traefik). Every generated absolute URL is resolved **per request** by `src/infra/publicUrl.ts` with this priority:

1. `PUBLIC_BASE_URL` env var — hard override, pins one canonical address
2. `X-Forwarded-Proto` / `X-Forwarded-Host` headers set by the reverse proxy
3. The `Host` header of the incoming request

**Affected URLs:** stream URLs handed to the web UI (`/live.m3u8`, `/api/proxy`), proxied image URLs, and TV device-pairing verification links. Password-reset mails use the configured address (1) only; without one the mail gives the path to add to the usual address.

**Proxy configuration:**
- **Caddy** — a plain `reverse_proxy` block is enough (it preserves `Host` and sets `X-Forwarded-Proto` by default)
- **nginx** — add `proxy_set_header Host $host;` and `proxy_set_header X-Forwarded-Proto $scheme;`

**PWA note:** the web app's service worker (active only on HTTPS origins) serves the SPA shell for page navigations. Server-rendered paths (`/contentmanager`, stream endpoints) are on its denylist so they always reach the server. A new server-rendered page goes on the denylist in `public/sw.js`.

---

## TMDB Integration

Set `TMDB_API_READ_TOKEN` to enrich movies and series with posters, backdrops, descriptions, cast, director, genres, countries, original language, mood keywords, episode stills and channel logos.

Names are cleaned before searching (channel prefixes, language and quality tags removed), several query variants are tried, and a result is accepted only when its name and year agree with ours:
```
Zee5 Originals : Maa Hai Na 4K   →  search "Maa Hai Na"
Karz 2002                        →  "Karz", only a 2001–2003 release
```

Details, grouping rules and the one-time fix-up steps: [[skill-titles-and-tmdb]]. If TMDB is unavailable or the token is not set, the fields are silently omitted — nothing breaks.

---

## Authentication

Login (email/password, Google, Jellyfin, admin, TV device code), tokens, roles and rate limits: [[skill-auth-system]]. New users start inactive until an admin approves them.

**Admin login:** `POST /api/auth/login` with an admin email and `ADMIN_PASSWORD` makes or restores the admin account; with no admin email configured, any email does (a fresh install). `POST /api/auth/admin` with `{ password }` is the legacy admin login used by the Content Manager page.

### Route gate (who may reach what)

Decided in the Rust gate (`rust/crates/net/src/route_gate.rs`; Node's `src/server.ts` onPreHandler is the same rule for the way back). Every `/api/` and `/v2/` path needs `Authorization: Bearer <token>` except:
- `/api/auth/`, `/api/health`, `/api/images/`
- stream and file routes: `/api/proxy`, `/api/local/`, `/api/media/`, `/api/v2/download`, `/live.m3u8`, `/player/`, `/portal/proxy` (these carry their own stream token)

Then a role check: **admin only** (any method) are `/api/admin/`, `/api/v2/debug`, `/api/v2/refresh-*`, `/api/profiles`, `/api/config`, `/api/v2/reset-movies`, `/api/v2/get-token`. **Every other mutation** needs admin too, except the viewer's own data (`/api/user/*`, `/api/auth/device/authorize`, `/api/auth/logout`, `/api/v2/media-info`, `/api/v2/subtitles/kept`). A new non-admin mutation must be added to the own-data list.

---

## Search

`/api/v2/movies` and `/api/v2/series` with `search=` use a ranked title index, not a substring scan. Rust answers the "All" lists with its own index over the catalog snapshot (`rust/crates/catalog/src/catalog_search.rs`); Node's (`src/content/searchIndex.ts`) gives the same answers.

- Normalised: case, accents, punctuation and `&`/`and` don't matter; adjacent words are also indexed joined, so "spiderman", "spider man" and "Spider-Man" all match.
- Every query word must match the start of a title word, in any order.
- One-letter typos are tolerated, only for words with no prefix match.
- Ranked: exact title, starts-with, contains, whole-word, prefix, typo; a year in the query boosts matching titles; shorter titles first.
- Overrides keep the ranked order and never append moved-in items.

`GET /api/v2/search/people?q=&limit=` finds actors, directors, creators and writers by name (Rust: `rust/crates/discover/src/people_search.rs`; Node: `src/content/peopleSearch.ts`). Data layout, ranking and the People tab: [[skill-people-tab]].

## API Reference

### Browse (`/api/v2`, used by the web UI and TV apps)

| Endpoint | Description |
|----------|-------------|
| `GET /api/v2/groups` | Live channel groups |
| `GET /api/v2/channels` | Live channels |
| `GET /api/v2/movie-groups` | VOD categories |
| `GET /api/v2/movies` | Movies (paginated) |
| `GET /api/v2/series-groups` | Series categories |
| `GET /api/v2/series` | Series (paginated) |
| `GET /api/v2/channel-link` | Resolve live stream URL. Optional `id` (channel id) + `title` enable broken-stream tracking for this link |
| `GET /api/v2/movie-link` | Resolve VOD / episode URL. Params: `id` (file id), `series`, optional `title`/`category` (admin labels), and optionally `itemId` (the LIST item id the client browses by, e.g. the movie card's `id`) + `itemType` (`movie` \| `episode`). These key [[skill-stream-failures]]'s 3-strikes auto-hide; older clients that omit them still work (fallback: file `id` + kind, auto-hide only if that id is a verified movie list id) |
| `GET /api/v2/epg` | EPG data (whole guide, `[]` when none) |
| `GET /api/v2/epg/window?hours=6&ids=` | Programmes overlapping the next `hours` (1-24); ETag/304 ([[skill-profiles-epg]]) |
| `GET /api/v2/expiry` | Portal subscription expiry |

### Sync

| Endpoint | Description |
|----------|-------------|
| `GET /api/v2/refresh-groups` | Sync live groups |
| `GET /api/v2/refresh-channels` | Sync live channels |
| `GET /api/v2/refresh-movie-groups` | Sync VOD categories + trigger warm |
| `GET /api/v2/refresh-series-groups` | Sync series categories + auto-detect portal type |
| `POST /api/v2/refresh-epg` | Refresh EPG |

### Cache

| Endpoint | Description |
|----------|-------------|
| `POST /api/v2/warm-xtream-vod` | Warm VOD cache (incremental) |
| `POST /api/v2/warm-xtream-series` | Warm series cache (incremental) |
| `POST /api/v2/catchup-scan` | Full gap-fill scan |
| `POST /api/v2/cleanup-genres` | Remove empty genre DB entries |
| `DELETE /api/v2/clear-xtream-cache` | Wipe Xtream cache (triggers re-detection of portal type) |
| `POST /api/clear-cache` | Clear active provider in-memory cache |

### Config

| Endpoint | Description |
|----------|-------------|
| `GET /api/config`, `POST /api/config` | Server config (admin only; the GET includes provider credentials) |
| `GET /api/v2/provider-key` | Active provider key (`{type}_{host}`), any logged-in user; non-admin code uses this instead of `/api/config` |
| `POST /api/auth/admin` | Legacy admin login |
| `GET /api/v2/get-token`, `POST /api/v2/clear-tokens` | Stalker tokens (admin) |

Other route groups: auth ([[skill-auth-system]]), `/api/user/*` and `/api/admin/users` ([[skill-user-system]]), `/api/profiles` ([[skill-profiles-epg]]), `/api/admin/genres` and `/api/admin/items` ([[skill-content-manager]]), Discover, Home, People, Sports ([[skill-discover]], [[skill-home-rows]], [[skill-people-tab]], [[skill-sports]]).

### Broken streams (admin only)

Titles the portal still lists but whose stream is dead; rules and details: [[skill-stream-failures]].

| Endpoint | Description |
|----------|-------------|
| `GET /api/admin/stream-failures?status=active\|hidden\|all` | Failure rows, newest first |
| `POST /api/admin/stream-failures/{id}/test` | Re-resolve the link server-side and fetch the first bytes → `{ ok, status, error, item }`; resets the count on success |
| `POST /api/admin/stream-failures/{id}/unhide` | Undo an auto-hide (409 if the item wasn't hidden by this feature) |
| `DELETE /api/admin/stream-failures/{id}` | Dismiss (a new failure re-opens it) |

### Content Enrichment (admin only)

| Endpoint | Description |
|----------|-------------|
| `POST /api/admin/content-meta/enrich` | Trigger TMDB enrichment for any un-enriched titles. It also runs the backdrop-image retry pass, which nothing else triggers ([[skill-content-lifecycle]]) |
| `GET /api/admin/content-meta/status` | Enrichment progress/status |
| `POST /api/v2/catchup-scan` | Manual full-catalog reconciliation (see Cache Warming above) |

### Debug

| Endpoint | Description |
|----------|-------------|
| `POST /api/v2/debug/fix-live-icons` | Rewrite legacy cached channel logo URLs to the proxied `/api/images` format (in-place, no deletion) |
| `GET /api/v2/debug/epg?id=` | Raw EPG for a channel |
| `GET /api/v2/debug/vod-item?id=` | Raw portal item |
| `GET /api/v2/debug/episode-fetch?seriesId=&seasonId=` | Episode fetch diagnostics |
