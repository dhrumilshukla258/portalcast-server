# Rust server plan

Status (2026-12-04): approved. Phase 0 (the front door) is written and tested, on beta.

The model is Coplan's server (coplan-events-server), which went the same way from Node to Rust:
a Rust front that served the web UI and forwarded everything else to Node, then the SQLite layer,
then a parity check of every answer against Node, then the routes group by group until Node was
retired. We reuse its choices: hyper without a framework, rusqlite with bundled SQLite, mimalloc
on the static musl build, `unsafe` forbidden, the portable toolchain under `.cache/rust` with Zig
as the C compiler, and its release profile.

Goal: the PortalCast server becomes one Rust program. The move happens one area at a time, and
nobody who runs PortalCast has to do anything: same data folder, same database, same logins,
same `/api/v2` answers, same Docker image name, same native packages.

## What we have today

| | |
|---|---|
| Code | 38.7k lines of TypeScript (content 16.7k, routes 10.2k, services 3.8k, providers 2.6k, infra 1.2k, models 1.3k) |
| HTTP | hapi; 184 routes (`/api/admin` 61, `/api/v2` 51, `/api/user` 23, `/api/auth` 16, profiles 8, streaming/proxy, static web app) |
| Realtime | socket.io: casting receivers, active devices, admin log stream, portal metrics, per-user preference pushes |
| Storage | SQLite (WAL, 64 MB cache, mmap) through Sequelize; 26 models; `sync({ alter: true })` plus inline migrations at start |
| Heavy work | worker threads build the catalog snapshot, the people search index and the IMDb index |
| Outside | Stalker / Xtream / M3U portals, TMDB, IMDb datasets, OpenSubtitles / SubDL / Gestdown, Jellyfin, Google sign-in, SMTP, ffmpeg |
| Tests | 50 `node --test` files |
| Ships as | ghcr Docker image (node:26-alpine + ffmpeg, 394 MB), native packages (.exe / .deb / .dmg with a Node launcher), kiln linux build |

Measured on the NAS (2026-11-20): CPU about 0 % (the server mostly waits on portals), about
830 MB RAM, answers already in milliseconds.

**What Rust gives us:**
- **Memory:** expected about 100-200 MB instead of 830 MB.
- **Size:** a single binary, so the image is mostly ffmpeg, about 80-120 MB instead of 394 MB.
- **Startup:** nearly instant, with no JS to parse or JIT warm-up.
- **No stalls:** no event-loop pauses and no 4-thread libuv pool to clog.
- **Streams:** many concurrent streams through the proxy at very little cost each.
- **Packaging:** no Node launcher and no native sqlite3 module to vault.

What it does **not** change much is the time a single request takes, since that is already low.
Small NAS and Pi installs gain the most.

## Formats that must stay byte-compatible

Rust can produce all of these exactly, which is why nobody is logged out and no data is converted:

- **Passwords:** PBKDF2-SHA512, 64-byte key, hex salt, stored iteration count (`auth/password.ts`).
- **Tokens:** HS256 JWT, base64url, keyed by `JWT_SECRET` or the data folder's `secret.key` (`auth/jwt.ts`, `infra/serverSecret.ts`). Refresh tokens and device codes are rows in the same DB.
- **Provider credentials:** AES-256-GCM (`auth/crypto.ts`).
- **`xtream_cache` values:** zlib deflate (`services/xtreamCache.ts`).
- **SQLite:** the same file in WAL mode. Both servers use it during the move, under the rule below.
- **HTTP:** every JSON shape, header (`ETag`, `Cache-Control`, `X-IPTV`), status code and error body that clients read. The `/api/v2` contract doc is the reference.
- **socket.io:** v4 protocol (Rust: `socketioxide`), so web, TV and LG clients don't change.

## How the move works: Rust in front, Node behind

```
client ──► Rust (public port) ──► finished areas answered in Rust
                    └──────────► everything else proxied to Node on 127.0.0.1 (private port)
```

1. **Rust takes the public port from day one.** At first it only proxies, plus `/api/health` and the static web app. Node moves to a loopback port that Rust picks, and Rust starts and watches Node as a child process. The Docker image, packages and env vars stay the same from the user's side.
2. **Each area moves in one beta cycle:**
   1. Write the area in Rust.
   2. Run it in **shadow mode** on beta (GET routes): Rust answers, forwards the same request to Node, compares the two answers, logs any difference, and serves Node's answer.
   3. Once a week shows no differences on the NAS and TV, Rust serves the area.
   4. The Node code for that area is deleted a week after the switch (your existing rule: switch, then delete the old path).
3. **Write routes** (logins, admin changes, progress) can't be shadowed, because doing the write twice is wrong. They move only with tests built from shared cases: the same inputs and expected outputs, run against Node first and then against Rust.
4. **Who owns each table:** exactly one server writes a given table at any time. When an area moves, its tables move with it. Rust owns the schema from Phase 1 on, so Node's `sync({ alter: true })` is switched off and nobody else changes tables.
5. **Data that lives in memory** (catalog snapshot, people index, EPG, sports) moves together with every route that reads it. That way the two servers never keep two copies.
6. **Rollback:** each area has a setting, Admin › Settings › `rust.<area>` = on/off. Turning it off sends that area back to Node with no rebuild, until the Node code is deleted.

## Stack

Latest stable Rust, pinned in `rust-toolchain.toml`, edition 2024. The list of libraries stays short and well known:

| Need | Crate |
|---|---|
| runtime / HTTP | `tokio`, `hyper` + `hyper-util` directly (no framework, as Coplan): our own route table, limits and static files |
| SQLite | `rusqlite` (bundled SQLite): one writer and read-only readers on the blocking pool, as Coplan; prepared statements; plain SQL migrations |
| allocator | `mimalloc` on the static musl build (musl's own kept freed memory, measured on Coplan) |
| outbound HTTP / stream proxy | `hyper-util` client (streams), `reqwest` with rustls (APIs) |
| JSON / XML | `serde`, `serde_json`, `quick-xml` (XMLTV) |
| crypto | `hmac`, `sha2`, `pbkdf2`, `aes-gcm`, `rand`; `jsonwebtoken` only for checking Google ID tokens |
| compression | `flate2` |
| realtime | `socketioxide` |
| mail | `lettre` |
| logs / metrics | `tracing` (same lines in the admin log stream) |
| swapping indexes | `arc-swap`: snapshots are built on a blocking thread and swapped in with one atomic store, with no worker messages |

`cargo deny` and `cargo audit` run in CI and kiln, the same way `npm audit` does today.

Indexes are laid out by their data (your rule, with `peopleSearch.ts` as the reference): flat arrays,
string arenas with offsets, and integer IDs. Rust's structs and `Vec`s give us this directly, without
the typed-array workarounds JS needs.

## Where the code lives

A `rust/` folder inside **portalcast-server**, not a new repo: `Cargo.toml` at the root, sources
in `rust/src`, tests in `rust/tests` (as Coplan; split into workspace crates when it grows).

- Beta and main, releases, the ghcr image and the issue tracker stay as they are.
- Every beta tag ships both halves at matching versions.
- When Node is gone, `src/` is deleted and `rust/` becomes the root.

## Phases

The phases are ordered so the risky, stateful parts move after the foundation is proven. Each
phase is one or more beta cycles tested on the NAS and the TV before main.

| # | Area | Contents | Why here | Size (Rust lines, rough) |
|---|---|---|---|---|
| 0 | Front door | Rust proxy on the public port, Node child process on loopback, static web app (precompressed, immutable cache headers), `/api/health`, WebSocket upgrade passed through, shadow/compare plumbing, per-area switches | Proves zero behaviour change and under 1 ms added. Packaging and kiln get sorted out once, here | 1.5k |
| 1 | Database and settings | Schema as SQL migrations matching today's tables exactly; Node's `sync({ alter })` off; settings (Admin > env > default); data folder, `secret.key`, backups, integrity check | Everything else stands on it | 2.5k |
| 2 | Accounts | Login, Google sign-in, TV device pairing, refresh tokens, JWT gate for every route (it replaces hapi's `onPreHandler`), users, profiles, user management, security events, email, socket.io | Small, fully specified, well covered by tests. Moving it also removes most of the original author's remaining code | 4k |
| 3 | Streaming | Live HLS proxy, `/api/proxy/stream`, portal proxy, segment cache, stream tokens, stream failures, ffmpeg transcode, circuit breaker | Where Rust's per-stream cost matters most | 4k |
| 4 | What clients read | Catalog snapshot and views, `/api/v2` movies/series/channels/EPG, Discover, home rows, people and person pages, sports, search, image cache and relays | The hot read paths. Shadow mode covers nearly all of it | 10k |
| 5 | Enrichment and jobs | TMDB, IMDb datasets and matching, meta enrichment, title cleaning, subtitles (OpenSubtitles/SubDL/Gestdown), Jellyfin source, local library scanner, job runner, downloads | Background work. It moves once the data it writes has a Rust owner | 8k |
| 6 | Providers and admin | Stalker, Xtream, M3U, the portal cache (`xtreamCache`), portal pace and health, content manager, admin pages and APIs | Last, because each provider has its own quirks, tested against real portals | 7k |
| 7 | Node gone | Delete `src/`, the Node launcher and the sqlite3 prebuild; Docker image becomes Rust binary + ffmpeg; native packages become a single binary; new kiln toolchain | | — |

Total: roughly 35-40k lines of Rust, close to today's size.

### Guide fixes that go with Phase 4 (owner, 2026-12-04)

The provider's guide is wrong for some channels; the guide's move to Rust fixes these instead
of copying them:

- **A channel's guide is another channel's.** "AMC 4K cc" plays The Walking Dead while its guide
  lists AMC's movies (Evan Almighty); "AMC+ 4K"'s guide is the Walking Dead marathon. Admin gets
  "use the guide of channel X" per channel (or "no guide"), applied to Live TV, the guide and
  Sports alike.
- **Two channels' guides merged into one.** ZEE BUSINESS's guide holds its own programmes and,
  at the same times, a sports channel's (cricket, volleyball), so Sports listed it for cricket.
  Today the fix is Admin > Settings > Sports, "channels not used". Detecting it automatically
  needs care: 515 of 2,070 channels with a guide have overlapping programmes (movie and Nat Geo
  channels too, and Sportsnet+), so overlap alone cannot be the rule. Candidates, measured on
  the owner's guide before choosing: a track of the guide that matches another channel's guide
  exactly; a news or business group never hosting a match.

## After Node is gone: "More like this" (owner, 2026-12-04)

Plot-based recommendations (the idea of Karpathy's 2023 awesome-movies demo), built for
thousands of viewers. Requests never compute similarity:

- A background build, rerun as titles change: TF-IDF over overview + tagline, plus people
  (director, writers, cast) and genres, through an inverted index (never every title against
  every other). New titles are added one at a time.
- What's kept: each title's top ~30 neighbours as packed ids (100k titles x 30 x 4 B, about
  12 MB), also saved to a file so a restart doesn't rebuild. The vectors are dropped after
  the build.
- A title's "More like this" is a lookup; a personal Home row merges the neighbour lists of
  the viewer's recent titles, blended with what people watch, cached by the Home version.
- No external API (other installs, privacy). A local embedding model only if TF-IDF falls
  short, as an Admin setting that's off by default.
- Measured before it ships: build time on the NAS, resident memory, request p50/p95.

## Rules every phase keeps

- **Clients:** no client changes are needed. If an area finds a bug it wants to fix, the fix ships as a normal, separately tested change in every client.
- **Measurements:** p50/p95 latency, peak memory, binary/image size, stream start time. Each is measured before and after the phase and recorded in this file. No phase is allowed to be slower or use more memory.
- **Tests:** each area brings its cases from the 50 existing test files as shared fixture files, which the Node tests (until deletion) and the Rust tests both load.
- **Security:** no `unsafe` in our code; every outbound URL and redirect is checked the way it is today; `TRUSTED_PROXIES` behaves the same; gitleaks before every commit and push.
- **Existing installs:** an existing install upgrades by pulling the image or installing the package, nothing else. Older TV app versions keep working.

## What's needed from others

- **kiln (Rumble):** a Rust toolchain in the vault (rustc/cargo with the linux x64 gnu and musl targets) and a vendored crate set for `Cargo.lock`, the same way `portalcast-server-npm` is pinned today. To be asked when Phase 0 starts.
- **Owner:**
  - Approve this order.
  - Approve the `rust/` folder.
  - Each phase's beta on the NAS and TV, as today.

## Phase 0: the front door (done, 2026-12-04)

- `portalcast` (rust/src/front.rs) holds `PORT` on all addresses, starts `node dist/server.js`
  with a fresh token, waits for `/api/health`, and streams every request to it. Node listens on
  a Unix socket in a private folder (loopback on Windows) and exits when the front door's stdin
  pipe closes; if Node exits, the front door exits.
- Node sees the real client address: `x-portalcast-peer`, believed only with this start's
  `x-portalcast-front` token (src/infra/frontDoor.ts); clients' copies are removed. Rate limits,
  bans, the security log, `TRUSTED_PROXIES` and socket.io's device list work as before.
- WebSocket upgrades (socket.io) pass through as a byte pipe.
- `TLS_CERT_PATH` set: Node keeps the port and serves HTTPS, as before (TLS moves to Rust later).
- Native packages and `npm start` run Node alone, unchanged.
- Docker: a `rust:1.100.1-alpine` stage builds the static binary; `CMD ["/app/portalcast"]`.
  `command: ["node", "dist/server.js"]` in a compose file runs Node alone as before.
- Tests: rust/tests/front.rs runs the real binary against a stand-in Node (address, forged
  headers, bodies, streaming, upgrade); test/front-door.test.ts checks Node's side.
- To measure on the NAS beta: added time per request, front door memory (Coplan's: 7 MiB),
  web app load time before and after.

## The request gate (done, 2026-12-04)

Before any route can be answered in Rust, the checks every request passes must live there,
or a Rust answer would skip them. They moved first (rust/src/security.rs, control.rs,
client_ip.rs, hygiene.rs, settings.rs):

- Rust finds the client address (`TRUSTED_PROXIES`, X-Forwarded-For, as clientIp.ts), owns the
  failure counts and bans, runs request hygiene (cases generated from requestHygiene.ts) and the
  sign-in and stream rate limits, and writes and purges `security_events`.
- It only decides: a refused request goes to Node with `x-portalcast-gate`
  (banned / suspicious / throttled), and Node answers it exactly as before (same status, body
  and headers: X-IPTV, CORS...), without checking or recording again.
- Node's routes report their events (wrong password, bad token, forbidden...) over the control
  socket; Admin › Security reads bans from Rust and events from the database as before.
- Settings: Rust reads the saved ones (`system_config`) after Node has set up the database,
  again whenever Node saves a setting, and every 30 s.
- Node run alone (native packages, `npm start`) keeps its own gate, unchanged.

## The web app's files (done, 2026-12-04)

rust/src/web_app.rs answers GET and HEAD for the page and the app's files, with the answers
Node gave (src/infra/webApp.ts on hapi + inert): same status, headers and body for 53 cases
that gen-web-app.ts records from Node itself (rust/tests/cases/web-app.json), including
hapi's gzip/deflate choice, ETags with their `-gzip` suffix, weak matches, 304s, CORS and
the security headers. Files are read once per version and compressed once, then served
from memory.

It leaves to Node whatever it cannot answer the same way: other methods, Node's own routes
(`/api`, `/uploads`, `/player/`, `/live.m3u8`, `/portal/proxy`, `/contentmanager`,
socket.io), paths that need decoding or normalising, Range requests, missing files and dates
it cannot read. Refused requests (the gate) also go to Node.

Node still logs every request: the front door streams a line per request it answered over
the control socket (`GET /access-log`), in the form Node's own log uses, password masked.

## Phase 1, step 1: the schema (done, 2026-12-04)

The front door sets up the database before it starts Node (rust/src/schema.rs): WAL, the
pre-profiles `user_progress` dropped as Node drops it, missing tables created, missing
columns added the way ensureColumns adds them (type only), missing indexes created, retired
indexes dropped. Each step stands alone; a failing one is logged (`schema_failed`) and the
rest run. Then the gate reads the saved settings, before Node starts.

The target is rust/schema/schema.sql: what Node's initDB settles on (two starts on an empty
database), recorded from Node by rust/schema/gen-schema.ts. Tests hold all three together:
test/schema-generated.test.ts fails when the models change without regenerating it,
test/schema-from-rust.test.ts checks that initDB changes nothing on Rust's schema, and the
Rust tests cover an empty database, an older one and a failing step. On a copy of a real
(development) database, Rust then Node gave exactly the schema Node alone gives, and Node
found nothing left to add.

Node still runs its own steps this beta cycle. Its log shows whether Rust left anything: no
"Migration: added" lines means none. After that cycle Node's steps are switched off
(`PORTALCAST_SCHEMA_OWNED`), and new columns are added to schema.sql through the models as
today.

## Phase 1, step 2: the server secret and login tokens (done, 2026-12-04)

rust/src/secret.rs resolves the secret as serverSecret.ts does (`JWT_SECRET`, else
`secret.key` of 32+ characters, else 48 random bytes written there, mode 600), right after
the schema and before Node starts: a new install's key is made by Rust and Node reads it.
The log says only where it came from. Login tokens are signed and checked with jwt.ts's
exact rules, against 21 checks and 4 signed tokens recorded from jwt.ts (gen-jwt.ts).

Settings written by Rust wait for accounts: they only matter once Admin › Settings is
answered in Rust, which needs the sign-in check (Phase 2) first.

## Phase 1, step 3: checked backups (done, 2026-12-04)

The nightly backup job still runs from Node's job runner (schedule, Admin › Jobs, the
folder and how many days to keep). Behind the front door, Node asks Rust for it over the
control socket and Rust (rust/src/backup.rs) does the work: VACUUM INTO a temporary file,
`PRAGMA quick_check` on the copy (no load on the live database), and only a sound copy
replaces today's file and lets the oldest go. A damaged copy is deleted and the job fails
with SQLite's findings, so a bad backup never pushes a good one out. Node alone backs up as
before. The one-off copy before a storage change (backupBeforeChange) stays in Node.

Phase 1 is done except settings writes (with Admin › Settings, after the route gate).

## Phase 2, step 1: the route gate (done, 2026-12-04)

Who may reach each API route moved out of server.ts into src/auth/routeGate.ts
(decideAccess, a plain function; Node alone runs it as before) and into
rust/src/route_gate.rs, checked against 1,040 decisions recorded from decideAccess
(gen-route-gate.ts: 26 paths, 4 methods, 10 kinds of caller, a small accounts table).

Behind the front door Rust decides for every request the request gate passed: open,
unauthorized, forbidden, or allowed with the account's current role. It records
token_invalid / token_user_disabled / forbidden itself and sends the decision in
`x-portalcast-access` (+ `x-portalcast-role`, percent-encoded), vouched by the token; a
client's copies are removed. Node answers the 401/403, or runs the handler as that user,
without looking the account up. Accounts are read from `users` once a minute per user, as
accountStatus does, and forgotten at once when an admin changes one (Node calls
`/accounts/forget`). CORS preflights, a missing secret or database, or an unreadable
Authorization header leave the decision to Node.

## Phase 2, step 2: refresh and sign-out answered by Rust (done, 2026-12-04)

The first API routes Rust answers itself: POST /api/auth/refresh (every client, every hour)
and /api/auth/logout, ported from auth.ts and services/RefreshTokens.ts (rust/src/auth.rs):
rotation, replay detection revoking the family, tokens from before records existed, disabled
or deleted users, and the security events. Checked against 27 situations recorded from the
real Node handlers (gen-auth-refresh.ts: answers, the refresh_tokens rows after, the events).

Rust's API answers are wrapped as hapi wraps them (rust/src/api.rs, 96 recorded answers:
CORS, security headers, compression from 1 KiB, accept-ranges). Every /api answer also carries
X-IPTV / X-Catalog-Version / X-Home-Version, whose inputs live in Node: Node sends them
(the "answer stamp", src/infra/answerStamp.ts) to `/answers/stamp` whenever they change,
looking every second.

Rust answers only what it handles exactly as Node: a POST with a small JSON object body, no
query, once Node's stamp has arrived. A signed-in caller's X-Home-Version comes from the stamp
too: it carries the version in parts (answerVersion.ts homeAnswerParts), `head + own[userId] +
tail`, where `own` holds each viewer's history counter for the active profile (step 7). Anything else (another content type, a body hapi would
read differently, prototype keys, a user id that is not a whole number) still goes to Node.

## Phase 2, step 3: password sign-in answered by Rust (done, 2026-12-04)

POST /api/auth/login (rust/src/auth.rs login, rust/src/password.rs): the account's own
password (PBKDF2-HMAC-SHA512 in Node's `iterations$hex` format, and the older bare-hex hashes),
and the admin password (ADMIN_PASSWORD) for an admin email, or for any email while none is set,
which makes or restores that admin account. Checked against 21 situations recorded from the real
Node handler (gen-auth-login.ts: answers, users and refresh_tokens rows, events). The password
check runs without holding the database lock. Settings adminEmail / adminEmails are now read
by Rust too.

Left to Node: an email that is not plain ASCII (JavaScript's lower-casing differs), a password
or client type that is not text.

## Phase 2, step 4: the TV's pairing poll answered by Rust (done, 2026-12-04)

POST /api/auth/device/poll (rust/src/auth.rs poll): pending, expired (marked so once), and an
approved code giving the TV its tokens (a 180-day TV session) and being used up, in one
transaction. Checked against 13 situations recorded from Node (gen-auth-pairing.ts). A stored
date not in Sequelize's own form, or a non-text device code, goes to Node.

Making a code (POST /api/auth/device/code, posted empty by the TV apps) is answered by Rust too
when the public address is set (PUBLIC_BASE_URL or Admin › Settings, as on the NAS): a
readable six-character code, five minutes, and the address the TV shows as a QR code. Without
one, Node answers, since it works the address out from the request's headers. 10 recorded
situations (gen-auth-pairing.ts, 23 with the poll).

Approving a code (/api/auth/device/authorize) moved to Rust in step 7.

## Phase 2, step 5: Google sign-in answered by Rust (done, 2026-12-04)

POST /api/auth/google (rust/src/google.rs verify, auth.rs google). ID tokens are checked as
google-auth-library checks them: RS256 by one of Google's keys, issuer, our client id, in date
with five minutes' leeway and at most a day ahead. 17 token situations recorded from the library
itself with a throwaway key, plus 11 sign-in outcomes and the early answers
(gen-auth-google.ts). Google's keys come over HTTPS (rustls, the system's CA certificates) and
are kept for as long as Google's Cache-Control says.

Left to Node: a first sign-in by someone who is not an admin, because Node emails the admin for
approval; a token signed by a key not in Rust's copy; an encoding Node reads more loosely; and
any time Google's keys cannot be fetched (logged `google_keys_unavailable`, retried after 30 s).

Kept as Node does it, worth a decision: an admin email signs in with Google even when that
account is disabled, because the admin path never checks isActive.

## Phase 2, step 6: Jellyfin sign-in answered by Rust (done, 2026-12-04)

POST /api/auth/jellyfin (rust/src/jellyfin.rs, auth.rs jellyfin_start / jellyfin_finish):
Jellyfin is asked (/Users/AuthenticateByName, the same request Node sends, 15 s, no redirects)
and its answer read as jellyfinAuthenticate reads it; then the account rules of auth.ts, the
user's Jellyfin token stored encrypted as Node stores it (rust/src/crypto.rs, AES-256-GCM, the
same key and format; Node's own encrypted values open in Rust's test). 25 situations recorded
from Node against a stand-in Jellyfin (gen-auth-jellyfin.ts).

Groundwork that came with it: rust/src/http_out.rs (requests out over HTTP or HTTPS, used for
Google's keys too); settings that are on/off, and saved secrets (`{"enc": ...}`), read as Node
reads them.

Left to Node: a first Jellyfin sign-in that must wait for an admin (Node creates the account
and emails the admin). Rust has asked Jellyfin by then, so Node asks again: Jellyfin keeps one
session per device id, and the id is the same, so this costs one extra request and nothing
else. A username or password whose 128 / 512 cut would fall inside a character JavaScript
counts as two also goes to Node.

Next in Phase 2: approving pairing codes (needs the signed-in viewer's X-Home-Version), then
users, profiles and user management.

## Phase 2, step 7: signed-in answers, and approving a pairing code (done, 2026-12-04)

Node's answer stamp now carries every signed-in viewer's Home version in parts
(`viewers: { head, own, tail }`, null without an active profile). A Node test checks that
`head + (own[userId] ?? 0) + tail` equals homeAnswerVersion for viewers with and without
history. Rust answers signed-in callers with their own X-Home-Version.

POST /api/auth/device/authorize (rust/src/auth.rs authorize): the code read as sanitizeCode
reads it, the first pending match approved for the token's user, an expired, used or unknown
code refused and recorded (pairing_code_invalid). Like Node, it checks the token's signature and
expiry and not the account. 9 more recorded situations (gen-auth-pairing.ts, 32 in all). Left to
Node: no valid token, a user id that is not a whole number, a code that is not plain ASCII text.

## Phase 2, step 8: the viewer's profile answered by Rust (done, 2026-12-04)

GET /api/user/profile (rust/src/account.rs profile): the first GET answered here, for a
signed-in viewer the gate let through. users.preferences is a JSON column Node reads and writes
back with JSON.stringify; rust/src/js_json.rs writes the stored text exactly as that would
(whole-number keys first, as JavaScript orders them) and leaves to Node anything it cannot
(fractions and exponents, numbers past 2^53, a key given twice, escapes JavaScript writes
another way, text that is not JSON). 31 situations recorded from Node (gen-user-profile.ts).
Left to Node: a query string, a body, HEAD.

Not yet: routes Node caches with an ETag and max-age (httpCaching.ts RULES; this one has no
rule), and routes that write viewing history, which Node keeps in memory with its counters.

## Phase 2, step 9: what the sign-in page asks, answered by Rust (done, 2026-12-04)

GET /api/auth/google/client-id, /api/auth/jellyfin/enabled and /api/auth/setup/status
(rust/src/sign_in_page.rs), for anyone the gate lets through, signed in or not. They read the
same settings the sign-ins already read here (Google client id, Jellyfin address, key and
switch, ADMIN_PASSWORD) and count admin accounts. 17 situations recorded from Node
(gen-sign-in-page.ts). Left to Node: a query string, a body, HEAD.

## Phase 2, step 10: Node's GET caching, and the category lists, in Rust (done, 2026-12-04)

rust/src/api.rs cached(): Node's caching of stable GET answers (src/infra/httpCaching.ts) on a
200: the weak ETag (`W/"` + the body's SHA-1 in base64url, 22 characters), `private,
max-age=N, must-revalidate`, `Vary: Authorization`, and a 304 with no body for an
If-None-Match that names it or `*` (30 situations recorded from Node, gen-http-caching.ts). A
`v` query (the year-long pinned answers) still goes to Node.

GET /api/v2/movie-groups and /api/v2/series-groups (rust/src/catalog_groups.rs): the active
profile's categories with the admin's overrides (renamed, hidden, ordered, own categories, what
a category holds) and "My Library" first, cached 600 s as Node caches them. Node's memos of
these tables are cleared by every write, so reading the tables gives what Node gives. 21
situations recorded from Node for each list (gen-catalog-groups.ts). The answer carries
`isPortal`; Node now sends it in the answer stamp (config/server.ts isPortal(), used by every
route that asked `providerType === "stalker"`). Left to Node: no categories yet (Node
redirects to the refresh), numbers that are not whole or past 2^53, a query, HEAD.
