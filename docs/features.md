# Portalcast Server — Full Feature Reference

---

## Table of Contents

1. [Environment Variables](#environment-variables)
2. [Provider Types](#provider-types)
3. [Portal Type Auto-Detection](#portal-type-auto-detection)
4. [Cache Warming](#cache-warming)
5. [Content Manager](#content-manager)
6. [Override System](#override-system)
7. [EPG Handling](#epg-handling)
8. [Profiles](#profiles)
9. [Live Stream Proxy](#live-stream-proxy)
10. [Reverse Proxy & Public URLs](#reverse-proxy--public-urls)
11. [TMDB Integration](#tmdb-integration)
12. [Authentication](#authentication)
13. [API Reference](#api-reference)

> **Clients.** Every client — the web UI in `public/` and the TV apps (device-code pairing) — logs in through the server's own user system and talks to `/api/v2/*`. The third-party-player compatibility layer (Xtream Codes API emulation, M3U/XMLTV playlist export, Jellyfin `.strm` generation, VOD category versioning) was removed on 2026-10-18; IPTV players such as TiviMate or Smarters are no longer supported.

---

## Environment Variables

### Portal (Stalker)

**Neither provider requires environment variables.** Both Stalker and Xtream config (hostname/port/mac/path/stb-type for Stalker; host/username/password for Xtream) are stored per-profile as JSON in `ConfigProfile.config` (`src/models/ConfigProfile.ts`) and set entirely through the browser UI's profile form (`POST`/`PUT /api/profiles`, see [Profiles](#profiles)). Switching or editing the active profile calls `serverManager.reloadConfig()` — no restart.

The `STALKER_*` env vars below only pre-fill the *default* values shown when creating a brand-new profile (`ConfigDefault` in `src/config/server.ts`) — they have no effect on an existing profile's stored config.

| Variable | Default | Description |
|----------|---------|-------------|
| `STALKER_HOST` | — | Portal hostname |
| `STALKER_PORT` | `80` | Portal port |
| `STALKER_HTTPS` | `false` | Use HTTPS for portal connection |
| `STALKER_PATH` | `stalker_portal` | Context path |
| `STALKER_MAC` | `00:1A:79:00:00:00` | MAC address for STB emulation |
| `STALKER_STB` | `MAG254` | STB type |

Every variable below except the server-start ones (`PORT`, `TLS_*`, `SQLITE_DB_PATH`, `JWT_SECRET`, `ADMIN_PASSWORD`, `NODE_ENV`, `UV_THREADPOOL_SIZE`) can also be set in **Admin › Settings**, which wins over the environment ([[skill-settings]]).

### Server

| Variable | Default | Description |
|----------|---------|-------------|
| `PORT` | `3000` | Listen port |
| `NODE_ENV` | — | `production`/`development` etc. |
| `LOG_LEVEL` | `info` | `debug`, `info`, `warn`, `error` |
| `JWT_SECRET` | generated | Optional. Signs logins and encrypts saved secrets; when unset, a key is generated once into the data folder (`secret.key`). See [[skill-settings]] |
| `ADMIN_EMAIL` | — | **Required for admin login.** Email address mapped to the admin account |
| `ADMIN_PASSWORD` | — | **Required for admin login.** Admin password — returns 503 if unset |
| `PUBLIC_BASE_URL` | — | Hard override for all generated URLs (e.g. `https://iptv.example.com`). If unset, URLs are derived per-request from `X-Forwarded-*` headers or the request host |
| `STREAM_IDLE_TIMEOUT_MS` | `60000` | How long a stream session can go quiet (no request) before the admin "active streams" view drops it — see [[skill-stream-tokens]] |
| `GOOGLE_CLIENT_ID` | — | Google OAuth client ID — enables Google sign-in for users and TV pairing |
| `TLS_CERT_PATH` | — | TLS certificate path (enables HTTPS on the server) |
| `TLS_KEY_PATH` | — | TLS key path |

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
| `ADMIN_EMAILS` | — | Comma-separated extra admin emails (in addition to `ADMIN_EMAIL`) |
| `TRUSTED_PROXIES` | — | `private` (any private/loopback address) or a list of proxy IPs/CIDRs. Lets the server see each viewer's real address for rate limits, the security log and automatic bans; without it every viewer behind a proxy shares one address and auto-bans stay off |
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

Two independent per-IP buckets, not one shared bucket — `RATE_LIMIT_MAX`/`RATE_LIMIT_WINDOW_MS` apply separately to each:
- **live**: `/live.m3u8`, `/player/*`
- **vod**: `/api/media/*`

Split this way (`src/server.ts`'s `onRequest` limiter) so a client hammering one (e.g. an hls.js retry loop with no backoff spamming `/live.m3u8`) exhausts only its own bucket and can't 429 the other content type for that same IP. Returns `429 Too Many Requests` when a bucket's limit is exceeded.

A separate, stricter limiter in the same `onRequest` hook throttles credential-guessing/spam-prone auth endpoints (`/api/auth/admin`, `/api/auth/login`, `/api/auth/forgot-password`, `/api/auth/reset-password`) — `ADMIN_LOGIN_RATE_LIMIT_MAX`/`ADMIN_LOGIN_RATE_LIMIT_WINDOW_MS`, default 5 per 5 min, keyed by `path:ip`. See [[skill-auth-system]].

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
| `EPG_EMPTY_RECHECK_HOURS` | `72` | A channel without a guide at two refreshes in a row is asked again only after this many hours (on one large portal 80% of the channels have none: about 8,000 fewer requests per refresh). Admin's Refresh guide asks every channel; `0` asks every channel every time |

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

Switching the active profile reinitializes the provider, stops the Stalker watchdog, clears the in-memory cache, and broadcasts a config-change event via WebSocket — no restart required.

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

Use after a long offline period to fill gaps the incremental warm misses (it stops at the first known item). Manually triggering it this way scans the **whole catalog**, no throttle, and — on its own — only reconciles the `XtreamCache` list cache (`vod_streams_*`/`series_list_*`); it never touches `ContentMeta`, the Discover tag tables, or `UserProgress` (see [[skill-content-lifecycle]] for the layer that does). That layer now reuses this same function automatically, scoped down — see below.

### Stale content sweep (automatic, rotating — new)

`sweepStaleContent()` runs automatically on the same 24h interval as the incremental warm (deliberately not also at startup — no need for an extra portal round-trip on every restart) by calling the catchup-scan logic above with three options the manual endpoint doesn't use: `genreIds` (a small rotating slice of 5 categories per run instead of the whole catalog — cursor persisted in `SystemConfig`, so a full pass completes gradually over many days rather than in one burst), `throttleMs` (a pace between categories), and `onRemoved` (prunes `ContentMeta`, its genre/country/theme tags, and any orphaned Continue Watching/`UserProgress` entry for every id the scan confirms gone — not just the list cache). Full detail → [[skill-content-lifecycle]].

### Cache key patterns

| Key | Content |
|-----|---------|
| `vod_streams_{category_id}` | Movie list for a genre |
| `series_list_{category_id}` | Series list for a genre |
| `series_info_{series_id}` | Seasons and episodes (stored compressed over 2 KB, see [[skill-storage]]) |
| `episode_index` table | Episode id -> series, episode number |
| `portal_series_source` | `"native"` or `"mixed"` |

---

## Content Manager

Access at `http://your-server:3000/contentmanager`. Password protected via `ADMIN_PASSWORD`.

Three tabs: **Live**, **VOD**, **Series**.

### Category operations

| Action | Description |
|--------|-------------|
| Rename | Override the display name (original is preserved in DB) |
| Hide | Exclude from all API responses |
| Reorder | Drag-and-drop or A-Z sort; persists `sort_order` |
| Reset order | Clear custom sort, restore original portal order |
| Create virtual | Add a new user-defined category (VOD/Series only) |
| Delete virtual | Removes the category; items moved into it are restored to their originals |

### Item operations

| Action | Description |
|--------|-------------|
| Rename | Override display name |
| Hide | Exclude from all API responses |
| Move | Reassign to a different category, including virtual ones (VOD/Series only) |
| Reorder | Drag within category; persists `sort_order` |
| Multi-select | Shift+click for range selection; all selected items get the same operation |

All changes are stored in `GenreOverride` and `ContentOverride` tables and applied transparently to every `/api/v2` browse response — the portal cache is never modified.

---

## Override System

Two database tables power the override layer:

### GenreOverride

| Field | Purpose |
|-------|---------|
| `genre_key` | Composite key: `{type}_{id}` e.g. `movie_42` |
| `display_name` | Renamed title (null = no rename) |
| `hidden` | Exclude from responses |
| `sort_order` | Custom position (null = original order) |
| `virtual` | True for user-created categories |
| `virtual_title` | Name of virtual category |

### ContentOverride

| Field | Purpose |
|-------|---------|
| `item_key` | Composite key: `{type}_{id}` e.g. `movie_12345` |
| `item_type` | `movie`, `series`, or `channel` |
| `display_name` | Renamed title |
| `hidden` | Exclude from responses |
| `target_category_id` | Category to move item into (supports virtual `vcat_*` IDs) |
| `original_category_id` | Source category (saved for restore) |
| `sort_order` | Custom position within category |

### Move semantics

When an item is moved, `target_category_id` is set and `original_category_id` is saved. When fetching a category, items moved away are excluded and items moved in are appended after applying sort order. Deleting a virtual category restores all items that were moved into it to their original categories.

### Virtual categories

Virtual categories have IDs prefixed `vcat_`. A virtual ID never reaches the portal — its items are read from `ContentOverride` + `XtreamCache` directly. Items can be moved into virtual categories freely — they appear under that category in all API responses and are excluded from their original category.

---

## EPG Handling

EPG data is fetched from the portal, cached in SQLite (`EpgCache` table, compressed with gzip), and served via `GET /api/v2/epg` (whole guide) and `GET /api/v2/epg/window` (only what overlaps the next few hours — what clients should use).

### Serving (`src/content/epgServe.ts`)

The stored guide is turned into one in-memory snapshot per guide version (rebuilt after each refresh and at startup, ~3 s for 549k programmes): the whole `{timestamp, data}` response gzipped once, plus a columnar programme store (one Buffer of programme JSON + `Uint32Array` start / stop / prefix-max stop / byte ranges). `/api/v2/epg` is a buffer send; a window is two binary searches per channel, prebuilt and gzipped once per hour.

`GET /api/v2/epg/window?hours=6[&ids=1,2,3]` — `hours` 1–24 (default 6). Response:
`{ timestamp, windowStart, windowEnd, data: { [channelId]: [{ start_timestamp, stop_timestamp, name, ... }] } }`
with every programme that overlaps `[windowStart, windowEnd)` (unix seconds), sorted by start. The window is hour-aligned — `windowStart` = start of the current hour, `windowEnd` = `windowStart + (hours + 1) h` — so a response still covers now..now+hours for the whole hour. Channels with no programme in the window are omitted. Programme objects are passed through as stored (same fields as `/api/v2/epg`). Weak `ETag`; `If-None-Match` gets a 304 (the body changes once per hour or after an EPG refresh). No guide younger than 12 h → `{ timestamp: null, windowStart, windowEnd, data: {} }`.

Bench (10,171 channels / 549k programmes, `scripts/bench`): `/api/v2/epg` 2.5 s → 46 ms p50; the 6 h window is 1.6 MB gzipped (vs. 6.8 MB) in 12 ms, 304 in 5 ms.

### Fetch strategy

- **On startup:** fetch immediately if cache is missing or stale (>12 hours)
- **Background job:** checks every 30 minutes; only fetches if stale AND server has been idle for >2 minutes
- **On-demand:** `POST /api/v2/refresh-epg`

### Concurrency

Channels are fetched 5 at a time with a yield between batches to avoid memory spikes on large channel lists.

### Storage

EPG XML is gzip-compressed before writing to SQLite, with transparent decompression on read and a fallback for legacy uncompressed entries.

### Title decoding

Xtream portals Base64-encode EPG titles. The server decodes them automatically — with fallback handling for both standard and URL-safe Base64 variants and non-Base64 plain-text titles.

---

## Profiles

Multiple portal configurations can be stored and switched without restarting the server.

- Each profile has its own channels, genres, and EPG cache
- Content overrides (`GenreOverride`, `ContentOverride`) are **global** — shared across all profiles
- Only one profile can be active at a time
- Switching profiles stops the current provider, clears in-memory cache, reinitializes the provider with new credentials, and broadcasts a config-change event via WebSocket
- Deleting a profile cascades to its channels, genres, and EPG cache

**Profile API:** `GET/POST/PUT/DELETE /api/profiles` and `/api/profiles/{id}/activate`

---

## Live Stream Proxy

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
3. Segments served at `GET /player/{token}.ts` — an opaque per-segment token replaces the older HMAC-signed resource ID scheme (see [[skill-stream-tokens]])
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

**Affected URLs:** stream URLs handed to the web UI (`/live.m3u8`, `/api/proxy`), proxied image URLs, password-reset links, and TV device-pairing verification links.

**Proxy configuration:**
- **Caddy** — a plain `reverse_proxy` block is enough (it preserves `Host` and sets `X-Forwarded-Proto` by default)
- **nginx** — add `proxy_set_header Host $host;` and `proxy_set_header X-Forwarded-Proto $scheme;`

**PWA note:** the web app's service worker (active only on HTTPS origins) serves the SPA shell for page navigations. Server-rendered paths (`/contentmanager`, stream endpoints) are on its denylist so they always reach the server. If you add new server-rendered pages, add them to the denylist in `public/sw.js`.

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

### Admin auth

Two ways in:

- **Normal login** — `POST /api/auth/login` with `ADMIN_EMAIL` + `ADMIN_PASSWORD` (auto-creates/promotes the admin user record)
- **Admin login** — `POST /api/auth/admin` with `{ password }` matching `ADMIN_PASSWORD` (used by the Content Manager UI)

**Bootstrap mode:** if neither `ADMIN_EMAIL` nor `ADMIN_EMAILS` is set, *any* email + `ADMIN_PASSWORD` logs in as admin, and a warning is printed at startup. Set `ADMIN_EMAIL` to lock this down.

### User auth

Email/password registration and login via `/api/auth/signup` and `/api/auth/login`. New users start as `pending` and must be approved by an admin before they can log in. Admins can approve, suspend, or promote users via the user management API.

### Google OAuth

`POST /api/auth/google` with a Google ID token. If the email matches `ADMIN_EMAIL` or `ADMIN_EMAILS` (comma-separated), the account is auto-promoted to admin. Otherwise it is created as a pending user awaiting approval. Requires `GOOGLE_CLIENT_ID` to be set.

### TV / device code pairing

For Samsung TV apps and other headless clients that can't do browser-based OAuth:

1. Device calls `POST /api/auth/device/code` — receives a short user code (e.g. `ABC-DEF`), a device code, and a verification URL (reverse-proxy aware)
2. The TV displays the user code
3. A logged-in user enters the code in the web UI (`POST /api/auth/device/authorize`)
4. Device polls `POST /api/auth/device/poll` with its device code — receives access + refresh JWTs once authorized (TV refresh tokens last 6 months)

Codes expire after 5 minutes. The device can poll until expiry. Expired/unclaimed codes are purged by the daily DB cleanup job, not by this flow itself — see [[skill-database]].

The web UI's `/verify` page (step 3) auto-redirects the user back into the app a couple seconds after successful authorization rather than leaving them on a static confirmation screen — relevant now that a logged-in user can reach it directly via a header menu entry ("Authorize a Device"), not only via a logged-out phone scanning a QR code with nothing else to do. Browser-history handling around login redirects was also hardened (`replace`, not `push`) to prevent a loop where pressing Back after logging in kept bouncing back to the login screen instead of reaching the page visited beforehand. Full detail → [[skill-auth-system]].

### JWT scope & role gating

All `/api/` and `/v2/` endpoints require `Authorization: Bearer <token>` unless explicitly exempted:
- Stream proxies (`/api/proxy`, `/api/media/`, `/api/v2/download`)
- Auth endpoints (`/api/auth/`), image proxy (`/api/images/`)
- Token-gated stream paths (`/live.m3u8`, `/player/`)
- Portal proxy (`/portal/proxy`)

On top of the JWT requirement, a role check applies:
- **Admin-only paths** (any method): `/api/admin/`, `/api/profiles`, `/api/config`, `/api/upload`, refresh/debug endpoints, `/api/v2/get-token`
- **All mutations** (POST/PUT/DELETE/PATCH) require the admin role, except user-owned data (`/api/user/*`) and device authorization

---

## Search

`/api/v2/movies` and `/api/v2/series` with `search=` use a ranked title index
(`src/content/searchIndex.ts`), not a substring scan:

- Normalised: case, accents, punctuation and `&`/`and` don't matter; adjacent words are also
  indexed joined, so "spiderman", "spider man" and "Spider-Man" all match.
- Every query word must match the start of a title word, in any order ("dark knight bat").
- One-letter typos are tolerated (edits generated per query word and looked up in a term index), only for words with no prefix match.
- Ranked: exact title, then starts-with, contains, whole-word, prefix, typo; a year in the
  query boosts matching titles; shorter titles first.
- Built once per catalog snapshot (fingerprint of size + ids) and reused; searches keep the
  ranked order through overrides and never append moved-in items.

### People search

`GET /api/v2/search/people?q=&limit=` (`src/content/peopleSearch.ts`) finds actors, directors,
creators and writers by name. Clients call it next to the title searches and show People plus,
when the query clearly names one person, "Movies & series with X".

- **Who:** everyone with a major credit on a catalog title (director, creator, first 10 billed
  cast), ~258k people.
- **Data layout (structure of arrays):** person *d* is the same index in every column: ids,
  popularity (major credits) and role flags in typed arrays; normalized names, display names,
  photos and the sorted word list each packed into one byte buffer with an offsets array;
  postings in one `Int32Array`. ~27 MB, almost nothing for the garbage collector to walk.
  People are numbered most popular first, so 1–2 letter prefixes stop after the top 20k.
- **Build:** in a worker thread with its own read-only SQLite connection (one scan of
  `title_people NOT INDEXED`, ~4–6 s; through an index it took 16–22 s), buffers transferred
  zero-copy and swapped in. The main thread pauses <60 ms. Rows are streamed in popularity order (`ORDER BY` in SQL, `each`, no row array) straight into growable packed buffers; the worker runs with a small young generation (8 MB) so short-lived strings are collected early. Peak memory during a build went from about +457 MB to about +250 MB (the live server briefly hit 867 MB of 1 GB with the old build). Never give the worker an old-generation cap: hitting it while sqlite3 is in native code aborts the whole process (measured). 30 s after start, then when
  enrichment or the people tidy changes people (at most every 15 min). Never `terminate()` the
  worker: killing it while sqlite3 closes aborts the process.
- **Query:** binary search for each word's prefix range, AND across words, one-typo fallback;
  preallocated scratch arrays, so a query allocates nothing per match. Ranked by word match,
  name equal to / starting with the query, then log(popularity). Typical 0.05–1.5 ms, worst
  ~2.5 ms; answers cached per normalized query (LRU 5000) until the next build, ~2 µs.
- **Featured:** the top hit names the query and leads every other hit two to one ("mohanlal",
  "shah rukh", "tom han"; not "khan", "tom"). Its titles come from the person page payload
  (cached in Discover's cache, built once for concurrent requests), ordered by titles they lead,
  then IMDb/TMDB votes.
- HTTP: `private, max-age=300` + ETag (`infra/httpCaching.ts`).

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
| `GET /api/v2/movie-link` | Resolve VOD / episode URL. Params: `id` (file id), `series`, optional `title`/`category` (admin labels), and — **new, optional** — `itemId` (the LIST item id the client browses by, e.g. the movie card's `id`) + `itemType` (`movie` \| `episode`). These key [[skill-stream-failures]]'s 3-strikes auto-hide; older clients that omit them still work (fallback: file `id` + kind, auto-hide only if that id is a verified movie list id) |
| `GET /api/v2/epg` | EPG data (whole guide, `[]` when none) |
| `GET /api/v2/epg/window?hours=6&ids=` | Programmes overlapping the next `hours` (1–24); ETag/304 — see [EPG Handling](#epg-handling) |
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

### Config & Auth

| Endpoint | Description |
|----------|-------------|
| `GET /api/config` | Get server config |
| `GET /api/v2/provider-key` | Active provider key (`{type}_{host}`) — any logged-in user. Non-admin code (the web UI) uses this instead of `GET /api/config`, which is admin-only and returns the full provider config incl. credentials |
| `POST /api/config` | Update server config |
| `POST /api/auth/admin` | Admin login — `{ password }` → JWT (Content Manager) |
| `POST /api/auth/signup` | Register new user — starts as pending |
| `POST /api/auth/login` | Email/password login → JWT |
| `POST /api/auth/google` | Google OAuth login → JWT |
| `POST /api/auth/refresh` | Refresh JWT |
| `POST /api/auth/device/code` | Request a TV pairing code |
| `POST /api/auth/device/poll` | Poll for JWT after pairing (device) |
| `POST /api/auth/device/authorize` | Authorize a pairing code (web UI) |
| `GET /api/v2/get-token` | Get API token (Stalker only) |
| `POST /api/v2/clear-tokens` | Revoke all tokens (Stalker only) |

### User Management (admin only)

| Endpoint | Description |
|----------|-------------|
| `GET /api/admin/users` | List all users |
| `POST /api/admin/users` | Create user |
| `GET /api/admin/users/{id}` | Get user |
| `PUT /api/admin/users/{id}` | Update user (approve / suspend / role) |
| `DELETE /api/admin/users/{id}` | Delete user |

### User Profile

| Endpoint | Description |
|----------|-------------|
| `GET /api/user/profile` | Get own profile |
| `PUT /api/user/preferences` | Update preferences. Pushes a `preferences_changed` Socket.IO event to the user's other logged-in sessions — see below |
| `GET /api/user/progress` | Get watch progress |
| `POST /api/user/progress` | Save watch progress |
| `DELETE /api/user/progress/{mediaId}` | Remove progress entry |
| `POST /api/user/clear-history` | Clear all watch history. Also pushes `preferences_changed` |

#### Real-time preference sync (Socket.IO)

Preferences (favorites, recent channels, last-selected category/TV group/channel, etc. — see [[skill-user-system]]) sync across a user's own devices in two ways: a pull on login and on tab focus/`visibilitychange`, and — since this session — an instant push. The client joins room `user:{userId}` by emitting `join_user_room` with its JWT once connected; the server verifies the token and joins that socket to the room. Every successful `PUT /api/user/preferences` or `POST /api/user/clear-history` then emits `preferences_changed` to that room only (never broadcast-to-all), and any other open session for that account calls `refreshProfile()` in response. Full detail → [[skill-user-system]].

### Profiles

| Endpoint | Description |
|----------|-------------|
| `GET /api/profiles` | List profiles |
| `POST /api/profiles` | Create profile |
| `GET /api/profiles/{id}` | Get profile |
| `PUT /api/profiles/{id}` | Update profile |
| `DELETE /api/profiles/{id}` | Delete profile |
| `POST /api/profiles/{id}/activate` | Switch active profile |
| `POST /api/profiles/{id}/enable` | Enable profile |
| `POST /api/profiles/{id}/disable` | Disable profile |

### Content Manager

| Endpoint | Description |
|----------|-------------|
| `GET /contentmanager` | Browser UI |
| `GET /api/admin/genres?type=` | List categories with override state |
| `POST /api/admin/genres/{type}` | Create virtual category |
| `PUT /api/admin/genres/{type}/{id}` | Update category (rename / hide / sort) |
| `PUT /api/admin/genres/{type}/reorder` | Bulk-set category sort order |
| `DELETE /api/admin/genres/{type}/{id}` | Remove category override |
| `DELETE /api/admin/genres/{type}/order` | Clear all custom sort order |
| `GET /api/admin/items?type=&category_id=` | List items with override state |
| `PUT /api/admin/items/{type}/{id}` | Update item (rename / hide / move) |
| `PUT /api/admin/items/{type}/{category_id}/reorder` | Bulk-set item sort order |
| `DELETE /api/admin/items/{type}/{id}` | Remove item override |

### Broken streams (admin only)

Titles the portal still lists but whose stream is dead. Every failed playback attempt is recorded; a **movie** that fails 3 distinct attempts within 24 h is auto-hidden (`ContentOverride.hidden`); episodes and live channels are recorded only. Full detail → [[skill-stream-failures]].

| Endpoint | Description |
|----------|-------------|
| `GET /api/admin/stream-failures?status=active\|hidden\|all` | Failure rows, newest first |
| `POST /api/admin/stream-failures/{id}/test` | Re-resolve the link server-side and fetch the first bytes → `{ ok, status, error, item }`; resets the count on success |
| `POST /api/admin/stream-failures/{id}/unhide` | Undo an auto-hide (409 if the item wasn't hidden by this feature) |
| `DELETE /api/admin/stream-failures/{id}` | Dismiss (a new failure re-opens it) |

### Content Enrichment (admin only)

| Endpoint | Description |
|----------|-------------|
| `POST /api/admin/content-meta/enrich` | Trigger TMDB enrichment for any un-enriched titles. Pass `includeBackdropBackfill: true` to also run the backdrop-image retry pass (`backfillBackdrops()`) — this is the **only** thing that ever advances it; the automatic startup/24h cycle never includes it. See [[skill-content-lifecycle]] |
| `GET /api/admin/content-meta/status` | Enrichment progress/status |
| `POST /api/v2/catchup-scan` | Manual full-catalog reconciliation of the `XtreamCache` list cache against the portal's own totals (adds + removes ids), no throttle. Only touches the list cache, not `ContentMeta`/`UserProgress` — the same underlying `catchupScan()` function is reused automatically in a scoped/throttled form by the daily stale-content sweep, see [[skill-content-lifecycle]] |

### Debug

| Endpoint | Description |
|----------|-------------|
| `POST /api/v2/debug/fix-live-icons` | Rewrite legacy cached channel logo URLs to the proxied `/api/images` format (in-place, no deletion) |
| `GET /api/v2/debug/epg?id=` | Raw EPG for a channel |
| `GET /api/v2/debug/vod-item?id=` | Raw portal item |
| `GET /api/v2/debug/episode-fetch?seriesId=&seasonId=` | Episode fetch diagnostics |
