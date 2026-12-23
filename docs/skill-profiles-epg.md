# Profiles & EPG

Multi-profile support and EPG (Electronic Program Guide) handling. Where Rust keeps the provider's lists (`PORTALCAST_LISTS=rust`) it also changes the profiles (`rust/crates/admin/src/admin_profiles.rs`, below); else Node holds the profile CRUD, the provider session and the guide fetch. Rust answers the guide routes (`GET /api/v2/epg`, `/api/v2/epg/window`, `rust/crates/tv/src/guide.rs`) and leaves to Node what it cannot match (a Range request and the like). Source: `docs/rust-server-plan.md` "Where it stands".

Related: [[skill-stalker-provider]], [[skill-xtream-provider]], [[skill-database]]

---

## Profiles

Multiple portal configurations stored in `ConfigProfile`. Only one is active at a time.

### Each profile's ids in their own range
Two portals both have a category 12 or a movie 5001, and most stores are keyed by those numbers
(category lists `vod_streams_<id>`/`series_list_<id>`, `content_meta` `movie_<id>`, tags,
`episode_index`, TMDB matches, content manager edits, the catalog snapshot). So that two or three
profiles never share them, every profile but the first sees its portal's ids moved:

- `config/profileSlots.ts`: `system_config.profile_id_slots` = `{ profileId: slot }`. The first
  profile to be active takes slot 0 (the portal's own ids: a one-profile server and the data
  every server already has never change); each other profile takes the next slot the first time
  it is activated (`switchProfile` asks before switching, so a profile that cannot get one is not
  made active). Slots are never given twice; 32 in all. When a profile takes a slot other than 0,
  its `Channel`, `Genre`, `EpgCache`, `ContentCache` rows and `epg_empty_<id>` are dropped (they
  held the portal's ids) and fetched again, as an edited profile's are.
- `providers/profileIds.ts`: `scopeProvider(provider, slot)` (applied in `serverManager.initProvider`)
  moves `id`, `category_id`, `tv_genre_id` of every answer to `slot * 2^48 + id` and moves
  `category`, `movieId`, `seasonId`, `episodeId`, link `id`/`series` and the guide's channel id back.
  Only plain numbers move ("*", 0, `12345:2` pass as they are); an id outside the profile's range
  goes in as it is. Everything else (tokens, `cache`, Stalker helpers used by downloads) is the
  provider's own. 2^48 holds every portal id (M3U ids are 48-bit); ids stay safe integers, which
  both apps (the TV app reads ids as text) and SQLite keep exactly.
- `stalkerApi.setActiveChannel` (live.ts) is the one direct call with an id; it gets `portalId()`.
- Values about the portal itself rather than its ids use `profileKey(key)` (`key@<slot>`, as is
  in slot 0): `portal_series_source` (series as their own section, or inside VOD).
- After a switch the catalog snapshot is rebuilt (`rebuildCatalogSoon`), as it holds the active
  profile's categories.

### What's profile-scoped
- Everything keyed by portal ids, through the ranges above
- `Channel` and `Genre` DB rows: each row has a `profileId`
- `EpgCache`: per-profile EPG data
- `UserProgress`: progress is tied to the active profile
- Category overrides (`GenreOverride.genre_key` is `p{profileId}:{type}_{id}`, [[skill-content-manager]])

### What's global (not profile-scoped)
- `User` and auth data, settings, subtitle accounts
- TMDB data keyed by TMDB ids (people, credits by `movie:<tmdbId>`) and channel logos by channel
  name: the same for every portal

### Profile switching
1. `POST /api/profiles/{id}/activate`
2. `switchProfile` gives the profile its id slot (above) and makes it active
3. `serverManager.reloadConfig()` reinitializes the provider with the new credentials (the old Stalker watchdog stops)
4. `stalkerApi.clearCache()` clears the in-memory cache
5. Rebuilds the catalog snapshot (`rebuildCatalogSoon`)
6. Broadcasts `config_changed` (`{ timestamp, hash }`, `hash` = `configStamp(config)`, `src/infra/configStamp.ts`: an HMAC-SHA256 with the server secret; clients only compare it) to signed-in sockets; clients re-initialize

No server restart. The route is `src/routes/account/profiles.ts`; all profile routes need admin.

Where Rust answers these routes (`rust/src/admin_desk.rs` area `profiles`; `RUST_LEAVE=profiles` leaves them to Node), it writes the row, takes the provider itself and then says `POST /__front/profile-changed {missing}` (`src/infra/profileCalls.ts`): Node loads the profile, makes its provider object anew without telling the front door to take it again, drops its copies, applies the title words, and sends the answer stamp. `config_changed` goes out after that. Until the server knows how it reaches the internet a change is answered with 503. When the provider can't be taken the change stays saved, the answer says so, and it is tried again every minute.

### Profile API

| Method | Path | Description |
|--------|------|-------------|
| `GET` | `/api/profiles` | List all profiles |
| `POST` | `/api/profiles` | Create profile |
| `GET` | `/api/profiles/{id}` | Get profile |
| `PUT` | `/api/profiles/{id}` | Update profile |
| `DELETE` | `/api/profiles/{id}` | Delete (cascades to channels, genres, EPG) |
| `POST` | `/api/profiles/{id}/activate` | Switch active profile |
| `POST` | `/api/profiles/{id}/enable` | Enable profile |
| `POST` | `/api/profiles/{id}/disable` | Disable profile |

---

## EPG Handling

EPG data for Stalker portals is fetched per-channel, compressed with gzip, and stored in the `EpgCache` table (SQLite). Served via `GET /api/v2/epg` (whole guide) and `GET /api/v2/epg/window?hours=6` (what both clients should use).

### Serving: snapshot + window

The guide is stored gzipped in `EpgCache` and served as `GET /api/v2/epg` (the whole guide) and `GET /api/v2/epg/window?hours=6&ids=` (`hours` 1-24, default 6; what both clients use). Behind the front door Rust answers both from a packed copy of the newest stored guide (`rust/crates/tv/src/guide.rs`; rebuilt when the newest row's id or time changes). Windows are hour-aligned and carry a weak ETag (`If-None-Match` gives 304).

Node's version (`src/content/epgServe.ts`, `getEpgSnapshot()`) gives the same answers and serves what Rust leaves to it. Behind the front door it builds a snapshot only on demand and drops it after `IDLE_DROP_MS` (5 min) idle; without the front door it builds one after each refresh and each hour and keeps it. A snapshot holds the gzipped whole body plus columns of the programmes that have not ended (start, stop, prefix-max stop, byte ranges), so a window is a binary search. Null when the stored guide is missing, or over 12 h old and all of it has ended: with the provider away, what is stored is served until its last programme ends, with its own time in `timestamp`. A guide over 12 h old is due all the same (`epgGuideStamp()`). `getEpgSnapshot()` / `epgGuideStamp()` are the read path for "is the guide stale?" checks (startup, `BackgroundJobService`); avoid `getEpgCache()` (a full parse) on request paths. `ETag` is in hapi's CORS exposed headers so the cross-origin Tizen build can revalidate.

### Another channel's guide, or none

Where the provider's guide of a channel is wrong, an admin chooses that of another channel, or none (Admin › Content, [[skill-content-manager]]). `rust/crates/base/src/guide_choice.rs` is the one place that decides it; `rust/src/guide.rs` lays it over the stored guide, and everything that shows a guide reads that: `/api/v2/epg`, `/api/v2/epg/window` (Live TV, the guide, now and next and the search in all apps) and Sports. `src/content/guideChoice.ts` is the same for what Node still answers.

- The guide of X is the one the provider gives for X, whatever is chosen for X: no chain, no circle. X not in the profile's channel list any more: no guide, and Admin says why.
- The stored guide is not changed; without the choice the channel's own shows again at once.
- The choices are read with every request (one indexed query) and are in the key of every `ETag` and of what Sports keeps, so an app sees a change the next time it asks for the guide (every 30 minutes at the latest while Live TV is used).
- A channel whose own guide nobody sees (it shows another or none, and no other channel shows its) is not asked for in a refresh, also not in one by hand. It keeps the programmes it had. An M3U guide is in memory: all are read.
- A guide that comes back into use (taken back, or chosen for another channel) is marked due in the same step (`system_config`, `epg_due_<profile>_<channel>`). If its programmes have ended, that channel alone is asked for, at once: one question. Not while the wait after a refused refresh goes on, and never within half an hour of that channel's last question, by a refresh or alone; it then stays due and is looked at every half hour, as one the provider refuses. An empty answer settles it, and does not count towards the 72 hours of a channel without a guide. The stored guide keeps its time, so the next refresh comes when it would (`fetch_due` in `rust/crates/lists/src/guide_download.rs`, `fetchDueGuides()` in `src/content/epg.ts`; whoever keeps the lists does it).
- With a group filter, a channel outside it is asked for when one inside shows its guide. The choices are read again at the end of a refresh, and what came into use meanwhile is asked for then.
- A choice does not move the catalog's version: the guide has its own tag, and no list of the apps shows it.

### Fetch strategy
- **Startup:** fetch immediately if cache is missing or stale (> 12 hours old)
- **Background job** (`BackgroundJobService`): checks every 30 minutes; fetches only if stale, the server has been idle > 2 minutes and `guideMayRefresh()` allows (not for a while after a refresh that was mostly refused)
- **On-demand:** `POST /api/v2/refresh-epg`
- **Every answer empty:** the stored guide stays with its time as long as it has programmes that have not ended, no channel counts as one without a guide, and the next try comes 6 hours later (`guideEmpty`, Rust `Waits::empty`)

### Storage
EPG XML is gzip-compressed before writing to SQLite (`EpgCache.data`). Transparent decompression on read. Legacy uncompressed entries are handled via fallback.

`writeEpgCacheParts()` / `storeEpgGzip()` in `src/infra/storage.ts` delete the profile's existing rows and insert the new one in one transaction (also for `profileId: null`), so a failure keeps the old guide and rows never pile up.

### Daily cleanup
`epg_cache` rows with `updatedAt` older than 7 days are removed by the nightly clean-up (`rust/crates/upkeep/src/cleanup.rs`, started by `runDbCleanup` in `server.ts`; [[skill-content-lifecycle]]).

### Concurrency
Channels are handed over 5 at a time (`CONCURRENCY_LIMIT`) with a yield and a pause between batches (`epgBatchDelayMs`, `EPG_FETCH_BATCH_DELAY_MS`, default 500; 0 in the benchmark harness in `scripts/bench`). The fetch runs inside `inBackground()` (`services/portalPace.ts`), so the portal actually sees one request at a time with `portalBackgroundGapMs` (default 1 s, `PORTAL_BACKGROUND_GAP_MS`) between them. A 429 pauses the queue (Retry-After, else 1 min doubling to 30 min), widens the gap and sends the request again (6 tries); the gap narrows again while the portal answers. Channels refused anyway (a 429 that outlasted the tries, a failed sign-in) are asked once more after the rest; one still refused keeps its running and upcoming programmes, read back from the served snapshot with `programmesOf()` (never the whole stored guide: that would hold a second copy for the hours the fetch takes). The catalog warm and catch-up scan use the same queue; play links and sign-in never queue, and a 429 does not count against the circuit breaker. On a big portal the first guide takes hours (logged every 500 channels); that is intended.

Channels without a guide: many have none at all (80% on one large portal). A channel whose answer was empty at two refreshes in a row is asked again only after `epgEmptyRecheckHours` (default 72, `EPG_EMPTY_RECHECK_HOURS`) and keeps its empty list meanwhile, so the stored guide is the same; from the third refresh the portal sees about a fifth of the requests. Only real answers count (a refused or failed request changes nothing); a channel that gets a guide is picked up at its next ask, a new channel is always asked, and channels no longer listed are forgotten. State per profile in `system_config` (`epg_empty_<profileId>`: channel id -> [empty answers in a row, last asked]). `POST /api/v2/refresh-epg` (Admin's Refresh guide) asks these too; `0` turns the skipping off.

### Xtream EPG
For Xtream providers, `XtreamClient.getEPG()` uses the portal's `get_short_epg` action (limit 24 entries per channel). EPG titles are Base64-decoded automatically. It bypasses the client's 6 h request cache (`makeRequest(..., { cache: false })`): the result goes straight into `EpgCache`, and caching 10k parsed responses only held memory.

### Title decoding (Xtream)
Xtream portals Base64-encode EPG titles. `decodeBase64Safe` in `xtream-client.ts` handles:
- Standard Base64
- URL-safe Base64
- Plain-text fallback (non-Base64 strings returned as-is)

### Debug endpoint
`GET /api/v2/debug/epg?id={channelId}` — returns raw EPG data for a channel. Useful for diagnosing missing or malformed EPG entries.

---

## Sync Endpoints

| Endpoint | Description |
|----------|-------------|
| `GET /api/v2/refresh-groups` | Sync live groups |
| `GET /api/v2/refresh-channels` | Sync live channels |
| `GET /api/v2/refresh-movie-groups` | Sync VOD categories + trigger cache warm |
| `GET /api/v2/refresh-series-groups` | Sync series categories + auto-detect portal type |
| `POST /api/v2/refresh-epg` | Refresh EPG |

---

## WebSocket Events

`SocketService` (`src/services/SocketService.ts`) emits to signed-in sockets:

| Event | Trigger |
|-------|---------|
| `config_changed` | Profile switched or config changed (`{ timestamp, hash }`) |

The web UI uses `config_changed` to reload when the active profile changes. Other events: [[skill-user-system]], [[skill-admin-dashboard]].

---

## Key Files

- `src/routes/account/profiles.ts` — Profile CRUD API
- `src/models/ConfigProfile.ts` — Profile Sequelize model
- `src/models/EpgCache.ts` — EPG cache model
- `src/content/epg.ts` — EPG fetch and cache logic
- `src/content/epgServe.ts` — Node's serving snapshot, windows, ETags
- `rust/crates/tv/src/guide.rs` — the same routes in Rust
- `rust/crates/base/src/guide_choice.rs`, `src/content/guideChoice.ts` — which guide a channel shows
- `src/config/profileSlots.ts`, `src/providers/profileIds.ts` — id ranges
- `src/infra/storage.ts` — `writeEpgCacheParts`
- `src/services/SocketService.ts` — WebSocket event broadcasting
- `src/serverManager.ts` — Provider lifecycle management