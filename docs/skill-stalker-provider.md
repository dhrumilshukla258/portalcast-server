# Stalker Provider — Skill Reference

Covers `StalkerAPI`, token management, the brake on sign-ins, caching strategy, and Stalker-specific routes. Key commits: `3dda72c`, `0d5cfbe`, `79f33b5`.

Related: [[skill-xtream-provider]], [[skill-stream-tokens]]

## Which side asks the portal

One portal account is one device: exactly one process asks it. `PORTALCAST_PROVIDER` in the container's environment decides at start (`rust/crates/provider/src/provider_side.rs` `Asks`); both sides log it.

| | Unset (default) | `rust` |
|---|---|---|
| Asks the portal | Node, `src/providers/stalker.ts` (below) | Rust, `rust/crates/provider/src/provider_stalker.rs` |
| Rust's routes | through Node (`/__front/provider`, `/__front/channel-link`) | in the same process |
| Node's routes and jobs | directly | `src/providers/rust.ts` `RustProvider` -> `POST /provider/ask` on the control socket |
| Downloads | Node, with the session's headers to every host | `rust/crates/provider/src/provider_downloads.rs`: one request per file, MAC and token to the portal's own host only |

With `rust`:

- **Never both, never back.** `assertAskedHere` makes the clients in Node refuse. What fails in Rust has failed. Node does not even open a connection to the portal (`rust/tests/both/two-processes.test.mjs`).
- Stalker and Xtream only; a playlist has `PORTALCAST_M3U` ([[skill-m3u-provider]]). Not with an outbound proxy or own certificates, nor when Node serves HTTPS itself: then Node asks.
- Node tells Rust the profile (`/provider/switch`): `start` changes nothing when repeated, `admin` stops the old client first and lifts what failed before. Without a client (the MAC does not open, another server holds `provider.lock`) IPTV is offline, nobody asks, and it is tried again every minute.
- Kept over a restart, by device: the token (`tokens`, `stalker_session`), the brake and an unfinished sign-in (`provider_sign_in`), the portal's pause (`provider_pause`). A sign-in is on the disk before its handshake goes out. The token row is never deleted, only replaced: some portals give no new token as long as the old session lives. A token without a readable note is renewed first, another device's is not used, and when the rows can't be read there is no client until they can.
- Rust never asks more often than Node would, but for the cases listed in `rust/tests/cases/gen-provider-stalker.ts` (`more`).
- **Back:** unset it and restart. Not while Admin > Overview says that signing in waits or that background work pauses: Node knows neither.

The rest of this page describes the client in Node, whose behaviour the Rust one has unless its header says otherwise.

---

## StalkerAPI (`src/providers/stalker.ts`)

Implements `IProvider`. Connects to a Stalker Middleware portal using STB emulation (MAC address + token auth). All portal calls go through `load.php` (or `portal.php` depending on `contextPath`).

### Configuration

Configured entirely through the browser UI's profile form — `POST`/`PUT /api/profiles` writes hostname/port/https/path/mac/stbType as JSON into `ConfigProfile.config` (`src/models/ConfigProfile.ts`). No environment variables are required. The `STALKER_*` vars below only seed the *default* values a brand-new profile is pre-filled with (`ConfigDefault` in `src/config/server.ts`) — editing an existing profile never reads them again.

| Variable | Default | Purpose |
|----------|---------|---------|
| `STALKER_HOST` | — | Portal hostname |
| `STALKER_PORT` | `80` | Portal port |
| `STALKER_HTTPS` | `false` | Use HTTPS |
| `STALKER_PATH` | `stalker_portal` | Context path prefix |
| `STALKER_MAC` | `00:1A:79:00:00:00` | MAC address for STB emulation |
| `STALKER_STB` | `MAG254` | STB type sent in headers |

### Token management
- Token is fetched via `getToken()` and cached in `NodeCache` under `"auth_token"` (1h TTL)
- **An empty cache is no reason for a handshake.** The last token the portal took (`lastKnown`, after a restart the row in `tokens`) is renewed with one `get_profile` when its hour is over; only if the portal refuses it is there a handshake. While the portal is away it is neither used nor replaced. A page or another odd answer three times in a row counts as refused. `system_config` `stalker_session` says whose it is and since when: another device's is not used
- A handshake answered without a token is a refusal; the log names the answer's fields (never values). The session there was is then renewed, and goes on if the portal still takes it; that is no failure for the circuit breaker
- Token refresh is protected by `profileRefreshPromise` — concurrent callers share one in-flight refresh
- `isProfileFetching` flag prevents re-entrant fetches

### Signing in, and its brake (`src/providers/signInBrake.ts`)

One portal account is one device. Too many sign-ins, or two sessions at once, can lock the owner out for good, so:

- **After a failed sign-in no new one starts for a while**, shared by every request. Only what the portal refused (401, 403, blocked, a proper answer without a token) doubles the wait from 30 s up to 30 min; a blocked account waits 30 min at once. Everything else (no connection, 5xx, a page instead of an answer, 429) waits at most 2 min and counts as "provider down" (503 `provider_unavailable`), so viewers are back soon after the portal is. A longer Retry-After is honoured.
- A success ends the wait, and so does an admin's action (get-token, a saved or switched profile, clear-cache), which also ends a sign-in under way: the next one starts after it and with the new details.
- **A refused question is not a dead session.** In a session younger than 5 minutes a 401 or 403 is returned as it is. Only when two different questions are refused with no answer in between is there one new sign-in, at least 30 s after the last; if it did not help, that time doubles.
- A handshake whose profile call failed for a passing reason is finished later with the same token, not started again. What becomes of an older token does not end it; Rust renews an older session, whose hour is over, before a new handshake when the portal refuses the begun one.
- Rust: a token's hour goes on while the machine sleeps (the clock on the wall jumps ahead by a minute or more), so after waking it is renewed before anything is asked with it. The pauses go by the clock that never jumps: setting the clock ends none.
- A live link is asked for again only when the answer held none, and once after a 5xx. Never after a refusal or a 429.
- A token is stored only once the portal has accepted it. A guide refresh that was mostly refused is tried again after 30 min, then 1, 2 and at most 3 h (src/content/guideWait.ts); every 30 min while the provider is away, and at once after an admin's action.

Tests: test/stalker-sign-in.test.ts.

### Watchdog

`startWatchdog` has no caller: no keep-alive is sent, and sessions last without it. `setActiveChannel(id)` only notes the channel. Don't start it without trying it on a real portal.

### Circuit breaker

`StalkerAPI.makeRequest()` uses a `CircuitBreaker` instance (`src/streaming/circuitBreaker.ts`). Opens after `CB_FAILURE_THRESHOLD` failures (default 5) within `CB_FAILURE_WINDOW_MS` (default 60s); cooldown is `CB_COOLDOWN_MS` (default 30s). Auth errors (401/403) do **not** count as failures — only network/timeout errors do.

### Caching strategy

Requests are cached in-memory with `NodeCache`:

| Action | TTL |
|--------|-----|
| `get_genres`, `get_categories`, `get_all_channels` | 6 hours (21600s) |
| `get_ordered_list`, `get_epg`, `get_short_epg` | 10 minutes (600s) |
| Default | 10 minutes |

Cache key excludes `token`, `timestamp`, `api_signature` (volatile fields) so equivalent requests share a cache entry. In-flight deduplication: `inFlight` Map prevents duplicate upstream calls for identical requests.

Concurrency: `pLimit(5)` limits simultaneous upstream requests to 5.

### URL construction

```
Base URL: http://{STALKER_HOST}:{STALKER_PORT}/{STALKER_PATH}
PHP URL:  /server/load.php  (or /portal.php if no contextPath)
```

---

## StalkerV2 Route (`src/routes/stalkerV2/`)

Internal browse API consumed by the web UI and TV apps. Not Stalker-protocol — uses `/api/v2/*` paths.

Key features added in this branch:
- **Portal URL parameter support** (commit `79f33b5`): `?portal=` param overrides the active portal temporarily, allowing multi-portal requests without switching profiles
- **Profile-based data isolation** (commit `eddd29e`): all DB reads scoped to the active `ConfigProfile.id`
- **VOD series logic refinement**: for mixed portals (single VOD endpoint, no separate series API), items are split by `{SERIES_FLAG}` (default `is_series`, override via env var); portals with a genuinely separate series endpoint are auto-detected instead and ignore `SERIES_FLAG` — result cached as `portal_series_source` (`"native"` vs `"vod"`) in `XtreamCache`

### Key endpoints

| Endpoint | Description |
|----------|-------------|
| `GET /api/v2/groups` | Live channel groups |
| `GET /api/v2/channels` | Live channels (profile-scoped) |
| `GET /api/v2/movie-groups` | VOD categories |
| `GET /api/v2/movies` | Movies (paginated) |
| `GET /api/v2/series-groups` | Series categories |
| `GET /api/v2/series` | Series list |
| `GET /api/v2/channel-link` | Resolve live stream URL |
| `GET /api/v2/movie-link` | Resolve VOD/episode URL |
| `GET /api/v2/epg` | EPG for a channel |
| `GET /api/v2/expiry` | Portal subscription expiry |

---

## cmdPlayerV2 (`src/streaming/cmdPlayer.ts`)

Every link a portal gives is its address alone: `StalkerAPI` takes off a player's name before it (`addressAlone`, "ffmpeg http://…"), so nobody else has to. `http://localhost/…` stays a command.

Resolves a Stalker `cmd` string (e.g. `ffrt http://localhost/ch/71_`) to a real stream URL by calling the portal's `get_link` action. Also handles catchup by passing `start_time` and `end_time` params.

---

## Live Stream

Live stream via `GET /live.m3u8?t={token}&id=...` — **`cmd` is never a client-visible query param** — the real cmd is resolved server-side from the opaque token (`mapChannel()` mints it when building the channel list; see [[skill-stream-tokens]]):
1. Token resolves to the real `cmd`, verified server-side
2. Resolves `cmd` via `cmdPlayerV2`
3. Fetches master HLS playlist from portal, rewrites segment URLs to `/player/{token}.ts` paths — a *fresh, per-segment* opaque token, not a signed resource ID
4. Segment cache maps sequence number → relative URL per stream
5. On 301/302/403, auto-refreshes master URL and updates cached base URL
6. Concurrent requests for the same stream share one upstream fetch

---

## Provider Switching

Switching the active profile:
1. Ends whatever the old portal had (sign-in brake, token, kept lists)
2. Clears in-memory `NodeCache`
3. Reinitializes the provider (new credentials)
4. Broadcasts `config-change` event via WebSocket (all connected clients re-initialize)

No server restart needed.

---

## Key Files

- `src/providers/stalker.ts` — StalkerAPI class (includes circuit breaker)
- `src/routes/stalkerV2/` — Browse API
- `src/streaming/cmdPlayer.ts` — Stream URL resolution
- `src/serverManager.ts` — Provider lifecycle (init, switch, teardown)
- `src/services/LiveStreamService.ts` — HLS proxy for live streams
- `src/streaming/circuitBreaker.ts` — Reusable `CircuitBreaker` class (configurable via `CB_*` env vars)

## Shielding viewers from the provider (Phase 5, 2026-10-22)

- **One call for the same link at once.** `makeRequest` shares an in-flight `create_link` between callers asking with the same parameters (two TVs, a double press): one portal call, all wait on it. Never cached: a later request asks again (`test/stalker-dedupe.test.ts`, fails on the old code).
- **Provider down: a clear answer at once.** `/api/v2/movie-link` and `/api/v2/channel-link` answer `503 { error: "The IPTV provider is not answering right now. Try again in a minute.", code: "provider_unavailable" }` without calling the portal when the health check already says offline, and when the call fails because the provider cannot be reached (breaker open, timeout, refused or reset connection). Other failures keep their 500. The apps show `error`; the local library is not affected (`streaming/providerDown.ts`, `test/provider-down.test.ts`).
- **Not done yet:** prefetching play links (detail opened, 90% of an episode). It ships off until two things are measured on the live provider: how long a link stays valid, and whether creating one disturbs a stream already playing on the account.
