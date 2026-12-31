# Xtream Provider — Skill Reference

Covers `XtreamClient` (the server connecting to an Xtream Codes source as its content origin), `XtreamCache` (the SQLite catalog cache every `/api/v2` movie/series route reads), dual-portal detection, and the warm/catchup/sweep cycle.

Related: [[skill-stalker-provider]], [[skill-content-lifecycle]], [[skill-content-manager]], [[skill-discover]], [[skill-stream-tokens]]

> **Scope.** This server does not emulate the Xtream Codes API towards players, export M3U/XMLTV playlists or generate `.strm` files. Every client logs in through the server's own user system and uses `/api/v2/*`. This doc covers only the **upstream provider** and its **cache**.
>
> **Which side asks.** Node (`xtream-client.ts`), or Rust (`rust/crates/provider/src/provider_xtream.rs`) with `PORTALCAST_PROVIDER=rust`: see "Which side asks the portal" in [[skill-stalker-provider]]. Downloads stay in Node; the account's end is asked by Rust and written as text by Node. `rust/tests/cases/provider-xtream.json` records what Node asks: change both together. Rust's title opening reads `portal_series_source` (`title_open.rs`).

---

## Which side keeps the lists

`PORTALCAST_LISTS` in the container's environment decides at start; `rust` works only with `PORTALCAST_PROVIDER=rust` and `PORTALCAST_M3U=rust` (else the lists stay Node's, log line `lists_kept_by`). It covers `channels`, `genres`, `epg_cache`, `episode_index`, and in `xtream_cache` `vod_streams_*`, `series_list_*`, `series_info_*`, `portal_series_source*`, `vod_cats`, `series_cats`.

| | Unset (default) | `rust` |
|---|---|---|
| Daily warm-up, clean-up, series info, comparison | `server.ts` timers, the code below | `rust/crates/lists/src/list_side.rs` in the order of `list_day.rs`; then it asks Node to enrich and to hide what is gone (`src/infra/listCalls.ts`) |
| The guide | `src/content/epg.ts` | `rust/crates/lists/src/guide_download.rs` |
| `/api/v2/refresh-*` | Node | `rust/crates/lists/src/list_routes.rs` |
| Admin's runs by hand, a category nobody opened yet, a watched series, a hidden title, an edited profile | directly | Node asks Rust (`askLists`, `src/content/listsFromRust.ts`) |

- **What else moves with it.** With `PORTALCAST_PROVIDER` and `PORTALCAST_M3U` both on, whatever the provider's kind, Broken streams is Rust's (`RUST_LEAVE=failures` leaves it); with the lists, Admin › IPTV with the profiles and title words is too (`RUST_LEAVE=profiles`). The start's line `admin_answered_here` names them.
- A list older than a day that Node has is served from there; Rust is only asked to look for what is new (`/lists/refresh`).
- **Much of a list goes only when it was missing twice**, whichever side keeps the lists: more than half of its films or series, more than 20 titles and a tenth, or more than 200 go only when a scan 20 hours to 3 days later misses the same ones again. The missing ids are noted in `system_config` `content_sweep_doubts`, which both sides read and write (`list_catchup.rs`, `src/services/listDoubts.ts`: change both together). A total of 0 never removes anything.
- **Never both.** Every writer in Node calls `refuseListWrite`, which throws and logs while Rust has them (`test/ownership.test.ts`).
- Node's copies in memory are dropped when Rust says what it wrote (`/__front/lists-changed`), before Rust asks for anything that reads them.
- What Rust does otherwise than the code below, on purpose, stands at the top of each `list_*.rs`.
- **Back:** unset it and restart; the rows are the same. Rehearsed in `rust/tests/both/lists.test.mjs`.

## XtreamClient (`src/providers/xtream-client.ts`)

Implements `IProvider`. Connects to any Xtream Codes-compatible portal via its `player_api.php` endpoint (this is the *upstream* portal's API — the server is the client here).

### Constructor
Reads from `initialConfig`: `hostname`, `port`, `https`, `username`, `password`. Credentials come from the active `ConfigProfile` in DB, not from env vars. `getToken`/`getExpiry` report the account's expiry.

### Request pipeline
1. Build cache key from sorted params (deterministic)
2. Check `NodeCache` (in-memory, 6 h TTL; `cache: false` skips it, e.g. for `get_short_epg`) — return immediately on hit
3. Deduplicate in-flight: if same request is pending, return the existing promise (`inFlight` Map)
4. Circuit breaker check — if OPEN, immediately throws (avoids hammering a failing portal; tunable in Admin › Settings, `CB_FAILURE_THRESHOLD`, `CB_FAILURE_WINDOW_MS`, `CB_COOLDOWN_MS`)
5. Fire `axios.get` to the portal's `player_api.php` with `VLC/3.0.16` User-Agent (maximizes portal compatibility)
6. On success: `breaker.recordSuccess()` + cache result; on failure: `breaker.recordFailure()` + clean up `inFlight`

**Something else in the place of a list is a failure, not an empty list** (an error page, `{}`, `null`, `{"user_info":{"auth":0}}`): `list()` throws, and it is kept for 60 s only. `[]` is an empty list. The same holds for a channel's guide, so a refresh cannot store "no programmes" for everything (`test/xtream-guide.test.ts`).

### Key methods

| Method | Portal action | Notes |
|--------|--------------|-------|
| `getChannelGroups()` | `get_live_categories` | Maps to `Genre[]` |
| `getChannels()` | `get_live_streams` | Maps to `Channel[]`; `cmd` is the portal's own live URL, tokenized by `mapChannel()` before it reaches a client |
| `getChannelLink(cmd)` | — | Returns cmd as-is (the `/live.m3u8` route resolves/proxies it) |
| `getEPG(channelId)` | `get_short_epg` | Decodes Base64 titles |
| `getMovies({ category, page })` | `get_vod_streams` / `get_vod_info` | Paginated; an episode id is read from `get_series_info`, never `get_vod_info` |
| `getMovieLink`, `getSeriesLink`, `getVodLinkByCmd` | `get_vod_info` | Stream URL for a film or episode |
| `getSeries({ category })` | `get_series` or `get_vod_streams` depending on portal type | |

### EPG title decoding
Xtream portals Base64-encode EPG titles. `decodeBase64Safe` and `decodeBase64Title` handle both standard and URL-safe variants, with a plain-text fallback.

---

## XtreamCache (`src/models/XtreamCache.ts` + `src/services/xtreamCache.ts`)

SQLite-backed persistent cache (table `xtream_cache`), with a size-bounded in-memory copy in front (30 min, least recently used first; a smaller one behind the Rust front door). TTL = **24 hours** (`TTL_MS`). Despite the name it is the catalog cache for *both* provider types' `/api/v2/movies`, `/api/v2/series`, the Content Manager item lists and Discover enrichment.

### Cache object (exported from `src/services/xtreamCache.ts`)

```ts
xtreamCache.get<T>(key)           // Returns value or undefined
xtreamCache.getMany<T>(keys)      // Batched read
xtreamCache.getWithStaleness<T>(key)  // Returns { value, isStale }
xtreamCache.set(key, value)       // Upserts with 24h TTL (setDeferred batches writes)
xtreamCache.delete(key)
```

### Cache key patterns

| Key | Contents |
|-----|---------|
| `vod_streams_{category_id}` | Movie list for a genre |
| `series_list_{category_id}` | Series list for a genre |
| `series_info_{series_id}` | Seasons and episodes |
| `episode_index` table | Episode id -> series, episode number ([[skill-storage]]) |
| `portal_series_source` | `"native"` or `"mixed"` |

Wipe all entries via `/api/v2/clear-xtream-cache` (`src/routes/stalkerV2/maintenance.ts`); this forces re-detection of the portal type. Keys are per profile (`profileKey`).

### `getOrRefreshVodStreams(categoryId)` / `getOrRefreshSeriesList(categoryId)`

Used by `/api/v2/movies` and `/api/v2/series` (`src/routes/stalkerV2/movies.ts`, `series.ts`). On a cache miss or stale entry, fetches from the portal, merges with the cached rows, and writes back.

**In-flight deduplication**: both functions are wrapped so only one refresh per `categoryId` is ever running at a time (`vodRefreshInFlight`/`seriesRefreshInFlight` maps, mirroring `StalkerAPI.makeRequest`'s own `inFlight` pattern). Without it, two concurrent calls for one category (e.g. a double-fired click) each read the same stale snapshot, fetch, merge and write back, and the last write silently wins.

---

## Mixed-Content vs Native-Series Portal Detection

Not "dual portal support" in the sense of running two portals — this is about **one portal's layout**: whether it exposes series through a separate API or crams them into the VOD list. Two layouts are auto-detected on the first series request (`src/routes/stalkerV2/series.ts`) and cached in `XtreamCache` under key `portal_series_source` (per profile):

**`"vod"` — Mixed-content portal**
- Movies and series share one `get_vod_streams` endpoint
- Items are split by the field named in the setting `seriesFlag` (env `SERIES_FLAG`, default `is_series`; `1` = series). Change it only if the portal names the field differently
- No dedicated series API exists on this portal

**`"native"` — Native series portal**
- Separate `get_series` / `get_series_categories` API
- `get_vod_streams` returns movies only; the series flag is irrelevant

Only a list of series categories decides: one with entries is `native`, an empty one `vod`. Anything else (a page, nothing, `false`) stores nothing: the stored layout stays, and no row means `vod`.

Clearing the cache forces re-detection. `isNativeSeriesSource()` memoizes the row for 10 minutes (`invalidateSeriesSourceCache()` after a write).

---

## Cache Warming

`warmVodCache()` and `warmSeriesCache()` run beside each other on startup and every 24 hours (`src/server.ts`), one category at a time between them and all other memory-heavy background work (`src/infra/heavyTurn.ts`: a turn per category, given on after 10 minutes at the latest; a warm-up waits 3 minutes in all, then no more; requests never wait for one), followed by `cleanupGenres()`, `warmSeriesInfoCache()`, `enrichContentMeta()` and `sweepStaleContent()`:
1. Fetch portal pages until a known item is found (incremental — stops early)
2. Insert only new items; both functions return `true` when they found something new
3. Upsert genres from actual content; `cleanupGenres()` removes empty genres

`warmSeriesInfoCache()` pre-fetches all seasons/episodes for every cached series (500 ms between series). `enrichContentMeta()` then runs for whatever is new ([[skill-discover]]).

### Catchup scan (`POST /api/v2/catchup-scan`)

Use after a long offline period. The incremental warm stops at the first known item, so gaps at the tail are missed. Catchup does full reconciliation per genre:

- **diff > 0** (portal has more): incremental scan from page 1; track `balance = new items found`; stop when `balance >= diff`. Also detects deletions from pages scanned via `seenPortalIds`.
- **diff < 0** (portal has fewer): scan ALL portal pages; build a complete ID set; filter local cache removing any item absent from portal, much of a list only when it was missing twice (`src/services/listDoubts.ts`); pick up any newly-added items too.
- **diff = 0**: skip (already in sync).

`fetchAllPages()` accepts an optional `startPage` parameter so already-fetched page 1 data can be reused.

### XtreamCache is never purged by age

`XtreamCache` is deliberately excluded from the nightly clean-up (Node `runDbCleanup` in `src/server.ts`, Rust `rust/crates/upkeep/src/cleanup.rs`). Write-once rows such as `series_info_*` are filled once by `warmSeriesInfoCache()` and never rewritten, so their `expiresAt` freezes at creation time and crosses any age threshold while the row is still read; deleting them forces a full catalog rebuild on the next warm cycle. See [[skill-database#Scheduled Cleanup]]. The nightly clean-up does purge expired `device_codes` rows and stale `EpgCache` rows.

### `catchupScan()` — also used by the automatic stale-content sweep

Manual (`POST /api/v2/catchup-scan`, `src/routes/stalkerV2/maintenance.ts`) and used by the automatic sweep. It compares the portal's own reported `total_items` against the locally cached count per category, doing a cheap bounded incremental scan when the portal has more, and only paying for a full-page scan when the total has dropped (the only way to know exactly which ids are gone). It accepts an optional `CatchupScanOptions` (`genreIds`, `onRemoved`, `throttleMs`) so [[skill-content-lifecycle]]'s automatic sweep can reuse this same detection logic, scoped to a small rotating slice of categories and with the actually-removed ids fed to `hideTitle()` (`catchupScan()` itself never hides titles); called with no options (the manual endpoint's usage), its behavior is unchanged: full catalog, no throttle, updates only the `XtreamCache` list cache.

`catchupScan()` returns `Promise<boolean>` — `true` if it actually ran, `false` if it was skipped because another scan (manual or automatic) already held its single global in-progress mutex. The manual endpoint ignores this; the automatic sweep does not — see [[skill-content-lifecycle]] for why that distinction matters there.

---

## Artwork

`buildIconUrl()` stores the portal's **real** `stream_icon`/`cover` URL in the cache (our own DB, never sent to a client as-is). Conversion to a same-origin proxied URL (`/api/images/proxy?u=…`, `proxiedImageUrl` in `src/providers/portalAssets.ts`) happens at serve time in `mapChannel` / `enrichArtworkFromTmdb` (`src/routes/stalkerV2/shared.ts`), which also prefer the TMDB poster when `ContentMeta` has one — see [[skill-discover]]. TMDB URLs are on `image.tmdb.org`, which `proxiedImageUrl()` deliberately doesn't proxy.

---

## Key Files

- `src/providers/xtream-client.ts` — XtreamClient implementation (includes circuit breaker)
- `src/services/xtreamCache.ts` — XtreamCache object, `getOrRefresh*`, warm functions, `catchupScan()`, `cleanupGenres()`
- `src/models/XtreamCache.ts` — Sequelize model
- `src/routes/stalkerV2/movies.ts`, `series.ts`, `maintenance.ts` — the `/api/v2` consumers of the cache (browse, warm/catchup/clear endpoints)
- `src/streaming/circuitBreaker.ts` — Reusable `CircuitBreaker` class (configurable via `CB_*` env vars)
- `rust/crates/provider/src/provider_xtream.rs` — Rust's client; `src/providers/rust.ts` — the way there from Node
