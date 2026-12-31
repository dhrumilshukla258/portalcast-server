# Admin Dashboard

The backend of the React admin panel (`/admin` in the web UI): stats, streams, portal metrics, user management, live socket feeds. The panel itself is documented in the webui repo (its `admin-panel` skill and `docs/skill-admin-panel.md`), not in this repo.

Related: [[skill-stream-tokens]], [[skill-content-manager]], [[skill-auth-system]], [[skill-user-system]], [[skill-discover]]

---

## Who answers

Settings, jobs, the set-up guide, Security and Users are answered by Rust (`rust/src/admin_desk.rs` says which area is on; the profiles only with `PORTALCAST_LISTS=rust`, the figures below only with `PORTALCAST_FIGURES=rust`), the rest and every area left to it by Node. Rust gates every `/api/admin/*` path (admin role needed, `rust/crates/net/src/route_gate.rs`) and does the request gate, bans and `security_events` recording (`rust/crates/net/src/security.rs`) before Node sees the request. Source: `docs/rust-server-plan.md` "Where it stands".

`/contentmanager` (the standalone page, [[skill-content-manager]]) is a second UI on the same genre/item endpoints as the panel's Content tab. Keep its routes.

---

## Backend endpoints

### `GET /api/admin/overview` (`src/routes/admin/overview.ts`)

The Admin front page in one answer: `health` (IPTV online, uptime, memory; `catalog`: the in-memory catalog's version, size and shadow checks when it is on), `needs` (pending users, active broken streams, severe security events in 24 h, unmatched / missing local titles, failed jobs, IPTV offline, `dataIssues`, `catalogDifferences`: answers of the in-memory catalog that differed from the database, see [[skill-catalog-snapshot]]), `watching` (stream sessions collapsed to one row per person and title), `runningJobs`, `today` (people signed in, connected devices, IPTV portal requests and failures, last hour's outbound count). The database counts are cached 15 s (`COUNTS_TTL_MS`) and computed once for concurrent callers; the rest is in memory.

Behind the front door, `needs.notices` holds what only the owner can do, whichever side answers the page (`src/services/ownerNotices.ts` asks the front door for them; left out when it does not answer): `[{id, what, toDo, since}]`, both texts ready to show (`rust/crates/admin/src/owner_notices.rs`; ids `subscription`, `account`, `profile`, `provider`, `key`, `disk`, `read-only`, `backup`, `database`, `memory`). Each is mailed once to `adminEmail` and `adminEmails`, some only after they stood for hours, and again only when it was gone for a day and came back; none that cannot be noted in the database first, but for a full disk and a database that cannot be written (once per run). One that a stop left under way goes once more after an hour. The state is `system_config.owner_notices`. Some of it is in `providerNotes`, `failedJobs` and `iptvOffline` too, which older apps show.

### `GET /api/admin/stats` (`src/routes/account/userManagement.ts`)

Admin-only (`requireAdmin`). Returns:

```ts
{
  users: { total, active, pending, admins, loggedInLast24h, loggedInLast7d },
  recentLogins: { id, name, email, role, lastLogin }[],  // top 10, newest first
  connectedDevices: number,      // socketService.getActiveDeviceCount()
  activeStreams: number,         // streamTracker.count()
}
```

`loggedInLast24h`/`loggedInLast7d` and `recentLogins` depend on `User.lastLogin`, set on every successful login path (Google, admin-bootstrap, email/password — see `src/routes/account/auth.ts`, `rust/crates/accounts/src/auth.rs`).

### `GET /api/admin/streams` (`src/routes/account/userManagement.ts`)

Admin-only. Returns `{ count, sessions }`, each session from `streamTracker.list()` through `publicSession()`: the shape of [[skill-stream-tokens]] (`type`, `kind`, `label`, `category`, `user`, `ip`, `startedAt`, `lastSeen`) with `resource` always `"unknown"` and `key` a short digest, so no stream address or key leaves the server; the page shows the `label`.

### `GET /api/admin/portal-metrics` (`src/routes/account/userManagement.ts`)

Admin-only. Returns `requestMetrics.snapshot()` (`src/services/RequestMetrics.ts`) — outbound request volume *to the upstream Stalker/Xtream portal*, not viewer activity (that's `/api/admin/streams`/`streamTracker`, a separate signal). Answers "how hard are we hitting the portal", useful for diagnosing portal-side rate limiting (429s) or spotting load before it becomes a problem:

```ts
{
  totalRequests: number, totalErrors: number, since: string,        // ISO timestamp, process start
  byCategory: { live, movie, series, epg, auth, other },             // running totals
  timeline: { bucket, count, errorCount }[],                         // 1-min buckets, 6h retained
  recent: PortalRequestEvent[],                                      // last 200, seeds the live view
}
```

In-memory only (bounded ring buffer + rolling bucket window — doesn't survive a restart, can't grow unbounded). This REST call only seeds the *initial* page load — the live feed after that comes over Socket.IO (see below), not repeated polling of this endpoint.

### Live Socket.IO feeds — server logs & portal metrics

Two admin-only live streams, same pattern for both: client emits a `start_*` event carrying the admin JWT (checked by `identify()`: a live account that is an admin now, or the admin password's token). Behind the front door Node sends lines and requests only while someone follows them (it asks every 2 s), so a feed starts up to 2 s late. See "Who may use the live connection" below.

- **Server logs** — `start_logging`/`stop_logging` → room `"logging"` → `server_log` events (`{ level, message, timestamp }`). Fed by `src/infra/logger.ts`, which wraps every `logger.info/warn/error/debug/fatal` call and also broadcasts it over the socket via `socketService.broadcastLog()` (set through `setLogBroadcaster()` to avoid a circular import between the logger and the socket service). This is the "logs" tab in the Admin Dashboard — there is no REST endpoint for it, it's socket-only.
- **Portal metrics live feed** — `start_portal_metrics`/`stop_portal_metrics` → room `"portal-metrics"` → `portal_request` events, emitted by `requestMetrics.record()` on every tracked portal call. The snapshot above paints first; the room carries everything after.

### User management — `/api/admin/users` (`src/routes/account/userManagement.ts`)

Route table and guards: [[skill-user-system]]. Specific here:

Backs the Users tab (approve pending signups, change role, disable, reset password, delete). `POST` creates an active user by default (`isActive` true, `role` `"user"`), so admin-created users skip approval. The list holds only `USER_FIELDS` (`id`, `email`, `name`, `role`, `isActive`, `avatarUrl`, `preferences`, `lastLogin`, `createdAt`, `updatedAt`). Deleting an account removes its progress, My List and subtitle choices in the same transaction, and no other user's rows.

### Broken streams — `/api/admin/stream-failures` (`src/routes/streaming/streamFailures.ts`)

Admin-only list/test/unhide/dismiss over the `StreamFailure` table — backs the Admin Dashboard's **Broken streams** tab. Detail: [[skill-stream-failures]].

### Content metadata enrichment — `POST /api/admin/content-meta/enrich`, `GET /api/admin/content-meta/status` (`src/routes/contentmanager/metaEnrichment.ts`)

Part of the Discover feature ([[skill-discover]]), surfaced here because it's a manual-trigger-only admin action. `enrich` starts `enrichContentMeta({ includeBackdropBackfill: true })` in the background (hours at the throttled rate, so never automatic; a second trigger while one runs is skipped with a warning, the `isEnriching` guard). `status` returns `{ total, byType, bySource }` counts from `ContentMeta` so the dashboard can show enrichment progress without polling the (potentially hours-long) enrich call itself.

---

## Who may use the live connection

**Which side holds it.** Rust, behind the front door (`rust/crates/accounts/src/live_connection.rs`, whose header says who is told what and what limits apply; `engine_polling.rs` is the protocol). It speaks socket.io over long polling only: the handshake offers no upgrade and a WebSocket gets a 400. `socketService` is then `src/services/liveSender.ts`, which passes Node's messages on. `SocketService.ts` with the socket.io package serves installs without the front door and `RUST_LEAVE=sockets`. A change to an event, a payload or who is told goes into both; `rust/tests/cases/gen-sockets.ts` records what Node does.

Every socket starts as a stranger: it is told nothing (device lists, counts, `config_changed`) and does nothing (cast, register). `join_user_room {token}` signs it in, which every web app version sends right after connecting; a `register` that came before waits for it. Accounts are looked at again every minute, so one that is switched off, is signed out everywhere (what an older token opened) or loses its admin role loses what it had; what the admin password opened ends with its token (an account's goes on). Only admins get devices' addresses. Tests: test/socket-sign-in.test.ts, `rust/crates/accounts/src/live_connection_tests.rs`, `rust/tests/front.rs`.

Rust only: changes of the devices are told together, a second later; a device's id can only be taken over by the same account or from the same address. Casts are limited (256 KB, 20 in 10 s). When all places are taken (2,000, or 200 from one address) the oldest app that has not signed in goes. A banned address opens no new session.

## `socketService.getActiveDeviceCount()`

How many devices there are (behind the front door: as Rust said within the last 2 s). A device is a live connection tagged `receiver`/`controller` via the `register` event — this is **app-open / paired-device state**, not "currently playing a stream" (that's `streamTracker`, a completely separate signal). Don't conflate the two when reading `/api/admin/stats`'s `connectedDevices` vs `activeStreams`.

---

## Design decisions worth knowing

- **"Active streams" identity is IP+resource-keyed, not session-keyed** — see [[skill-stream-tokens]] for why (HLS has no clean start/end event). The idle timeout (`STREAM_IDLE_TIMEOUT_MS`, default 60000 ms) controls how "sticky" the live view is; too short and actively-playing streams flicker out of the list if the player buffers ahead and goes quiet.
- **Frontend refresh rate for the Live Streams table is user-configurable** (free-text seconds input, persisted to `localStorage`), not hardcoded — deliberately, since different deployments have different tolerance for polling frequency vs. freshness. Changing it only affects how often the browser re-fetches; it never clears currently-displayed data (`setStreams(response)` is a single atomic replace, no flicker).
- **Movie/series titles shown in the streams table come from the frontend**, not resolved server-side from any ID — see [[skill-stream-tokens]]'s Lessons #2. The backend just stores whatever `title`/`category` query params arrive on the `movie-link`/`channel-link` request.

---

## Key Files

- `src/routes/account/userManagement.ts` — `/api/admin/stats`, `/api/admin/streams`, `/api/admin/portal-metrics`, user CRUD
- `src/services/RequestMetrics.ts` — portal request-volume tracking backing `/api/admin/portal-metrics` and the `portal_request` socket feed
- `rust/crates/accounts/src/live_connection.rs`, `src/services/liveSender.ts` — the live connection behind the front door
- `src/services/SocketService.ts` — the same in Node, without the front door: `getActiveDeviceCount()`, live logs (`start_logging`/`server_log`) and live portal-metrics (`start_portal_metrics`/`portal_request`) rooms, `identify()`
- `src/infra/logger.ts` — wraps `logger.*` calls to also broadcast over the `"logging"` socket room
- `src/models/User.ts` — `lastLogin` column
- `src/routes/account/auth.ts` — where `lastLogin` gets set
- `src/routes/contentmanager/metaEnrichment.ts` — `/api/admin/content-meta/enrich`, `/api/admin/content-meta/status` (see [[skill-discover]])
