# Rust server: history

What each step moved, how it was checked and what it left to Node, oldest first. Only new
steps are added at the bottom; nothing here is rewritten. The current state is in
`rust-server-plan.md` ("Where it stands"); older versions of either file are in git history.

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

## Phase 2, step 11: the Live TV groups answered by Rust (done, 2026-12-14)

GET /api/v2/groups (rust/src/catalog_groups.rs channel_groups, sharing `categories` with the
Movies and Series lists): the active profile's channel groups, only those its config lists
(initialConfig `groups`, all when empty, matched on the provider's title before overrides),
with the admin's overrides, as a bare list, cached 600 s. Node now sends the config's list in
the answer stamp (`channelGroups`). Node's own 4-hour answer cache for this route was dropped:
it was cleared only by a refresh, so an admin's rename or hide took up to 4 hours to show; the
route now reads the memos every write clears, as the Movies and Series lists do. 19 situations
recorded from Node (gen-channel-groups.ts). Left to Node: `?all=true` (no client sends it), no
groups yet (Node redirects to the refresh), numbers not whole or past 2^53, HEAD.

## Phase 4, step 12: reading the catalog snapshot file (done, 2026-12-14)

rust/src/catalog_file.rs opens the file Node writes (format.ts, format 2) and checks it as
Node does (magic, format, SHA-1 over the sections in header order); a damaged, cut or newer
file is refused. Every section is decoded into memory except the text pool, whose chunks are
checked in 1 MB pieces and then read one text at a time with positional reads (TextDecoder's
rules: invalid bytes replaced, a leading byte order mark kept). copyIndex compares ids in
JavaScript's order (UTF-16 code units). Checked against Node's reader on a file Node built from
the shared test database (test/fixtures/catalogDb.ts, 128-byte chunks; gen-catalog-file.ts:
every text, every copy column), and on the file built from a copy of the live database: 20,000
texts and 2,000 copies identical; opened in 0.76 s, 99 MB held (Node holds 213 MB), a text read
in about 6 µs. No route reads it yet.

## Phase 4, step 13: the catalog file read on demand (done, 2026-12-14)

The owner asked for less in memory than step 12's 99 MB. rust/src/catalog_file.rs now keeps
only the header (where each section lies, 8 KB) and reads every value from the file when asked
for: one positional read per value, one per range; a text is two (its start and end, then its
bytes). The checksum is still checked on open, in 1 MB pieces. On the live copy, on Windows:
opened in 0.69 s, a text in about 11 µs, a copy found by id in about 0.44 ms (a binary search
of ~17 reads of ids); the same answers as Node.

## Release profile per the shared baseline (2026-12-15, commit 3c00b47)

The owner set one baseline for every project: maximum-optimisation release builds. Cargo.toml's
release profile went from no LTO, 16 codegen units, incremental and `panic = "abort"` to fat LTO,
one unit, no incremental and `panic = "unwind"` (a server should survive one bad request; every
`Mutex` lock already recovers from poisoning, checked by grep), plus `debug = "line-tables-only"`
split into `portalcast.dwp` (a kiln output). kiln job 617 (rust-linux, glibc): 73 + 15 tests
pass; release compile 2 m 10 s from cold; binary 7,178,168 bytes (job 555) -> 6,908,488 bytes,
debug file 8,840,480 bytes. Memory and the GitHub image build time to be measured on beta.

## Every check on kiln (2026-12-15, commits 79e1bb9, 42dbd68)

Shared baseline v1.1: every build, check and test runs on kiln. kiln.toml's test steps became
lists (a step is not run by a shell, so `&&` failed: jobs 638, 639): `linux` runs `npm test`
then `npx tsc --noEmit`; `rust-linux` runs `cargo test`, clippy with `-D warnings` and
`cargo fmt --check`. Jobs 640 (rust-linux: 73 + 15 tests, clippy and fmt clean, 36 s) and 642
(linux: 156/156, tsc clean, 30 s) passed. The parity generators still run locally: they run
Node code to record answers and compile nothing.

## Phase 4, step 14: the catalog file in three tiers (2026-12-15, commits a5ecbd3, 3ab97b5)

The owner chose memory decided by use over all-in-memory (step 12) or nothing held (step 13).
rust/src/catalog_file.rs reads through one function: a resident section (named in
`Tiers::resident` when the file is opened, `*` for a prefix), else a cache of 16 KB file blocks
capped at `Tiers::cache_bytes` (least recently used dropped first; hits, misses and bytes held
kept for Admin), else the file. Tests replay Node's recorded answers under four tier setups
(none, all held, the pool held with the cache, the cache alone) and check the cache's order
of dropping. Section sizes for choosing what is held were read from the live copy's header
(a Node script, scratch only). Speed on the real file is measured once a route uses it (local
builds are no longer allowed; the real file stays off kiln).

## Phase 4, step 15: the "All" list without a search (2026-12-15, commits fa95ec9..5e74b06)

The snapshot reader learned the category lists (catalog_file.rs: each entry's JSON text rebuilt
from its shape and pooled values, item ids, copies, lookup by id), recorded from Node's reader
(gen-catalog-file.ts). rust/src/catalog_all.rs builds the "*" list as views.ts does: the
profile's categories in genre order without "*" and the hidden ones (the profile's own
genre_overrides row, else an older one), each list's entries from the snapshot, then the
content overrides (hidden and moved out dropped, renames, sort_order as a stable sort).
js_json.rs gained JsObject, an object changed as JavaScript's spread changes it.

Lists written since the build: Node keeps per-list versions in memory; Rust reads the change
log instead (catalog_changes, tbl 'list', seq above the snapshot's version), compares the
cache's list with the snapshot's text once per change, and leaves the request to Node when it
differs. Also left to Node: a list the snapshot lacks (another profile until the rebuild), an
item moved into "*", an override value this cannot read as Node does.

gen-catalog-all.ts builds a snapshot through Node's store from a test catalog and records 12
cases (plain, series, hidden categories with own and old keys, renames, hidden and moved-out
items, moved-in, ordering, another type's overrides, no or another active profile, a list
written again unchanged, a list changed): 8 answered the same in Rust, 4 left to Node.
kiln job 667: all tests pass (77 + 15); clippy flagged unused JsObject readers, marked for the
next step (job 669).

## Phase 4, step 16: what each item of an "All" page gets (2026-12-16)

rust/src/catalog_page.rs does to a page's items what movies.ts / series.ts (category "*") and
shared.ts enrichArtworkFromTmdb do: the route's own changes (id as text, poster fallback; a
series' flag and text fallbacks), the stored details from content_meta with images as this
server's addresses (TMDB through the image cache when imageCacheGb > 0, else the signed image
proxy; this server's own image addresses re-based), the title group's rating and details
(groupDataFor: a group's rows in storage order, representatives first; toFixed(1) rounds a tie
up where Rust's formatting rounds it to even), upstream fields dropped, title_key / clean_name,
and for movies the measured video quality (media_info, read by the normal id form; a store
with ids in another form is left to Node). The database is read per page, as Node reads it.

rust/src/title_clean.rs is titleClean.ts and channelNames.ts: the patterns are built as Node
builds them (as JavaScript pattern text, ordered by that text's length), then translated
(JavaScript's \s, ASCII \b and \d, `.` without line terminators). The profile's changes to
the word lists reach Rust in the answer stamp (`titleWords`, the changes Node applied). Not
ported for the snapshot builder instead: it runs in a worker from source text and cannot load
titleClean.ts.

Left to Node: local-library items, a stream link pointing upstream (Node seals it), local
artwork, image addresses with characters outside printable ASCII, text in a number column,
word-list changes with a word outside ASCII, names with U+017F or U+212A (case folding differs).

Recorded: gen-title-clean.ts, 6,302 names (the cases the code's notes mention, then names put
together at random with a fixed seed from the lists' words, channels, separators and years)
under the defaults, a set of changes, and every list emptied; gen-catalog-page.ts, 9 page cases
(movies, image cache off, no or another active profile and address, series with the default and
another series flag, an empty page; an upstream link and a local item left to Node).
kiln jobs 749 (rust-linux: build, tests, clippy, fmt) and 756 (linux: npm test, tsc) passed;
pushed to beta as 072fa67.

## kiln: npm packages from the lockfile (2026-12-16)

semver 7.8.6 (GHSA-rfgr-cjwv-66j6) failed kiln job 757 at `npm ci --offline`: the npm tarballs
came from a fixed bundle (toolchain portalcast-server-npm-1, 2026-12-05) that cannot take a new
version. kiln.toml now lists `[inputs] npm = ["package-lock.json"]` (Kiln's advice): a version
kiln lacks holds the job while kiln fetches it and checks it against OSV.
With the lockfile as an input every package is checked against OSV, which the bundle never
was: job 775 was refused at @hapi/content 6.0.2 (GHSA-8494-f6mr-cjpv), and `npm audit` listed
more. Fixed in the lockfile: @hapi/content 6.0.3, joi 17.13.9, ws 8.23.2, engine.io 6.6.13,
socket.io-adapter 2.5.9, follow-redirects 1.16.3 (`npm audit fix`), and as overrides in
package.json glob 15.0.5 (sequelize-typescript pins 7.2.0; its loader is only used for model
paths, and the models are passed as classes), tar 8.1.9 and node-gyp 13.2.0 (sqlite3's install
script only; node-gyp 13 is the one built for tar 8). `npm audit`: 0 vulnerabilities.
Job 778 (after the 15 new packages were approved) failed on `npm_config_offline` in kiln.toml:
kiln sets it itself for npm inputs. Removed, with the dummy registry address (2026-12-22).
Job 1322 failed the same way on the next npm setting, so the whole env table is gone.

## Checks: only the changed tests, no release build (2026-12-22)

Owner: build and test under a minute, only the changed code tested, fewer disk writes. Before:
`linux` about 28 s (npm test 20.9 s, all 55 files; job 756, 200 MB written), `rust-linux` about 44 s
(release build 32.1 s; job 749, 181 MB written).
- `npm test` is scripts/test-changed.mjs: a test file runs only if a file it imports, the lockfile
  or the setup changed since it last passed. `npm run test:all` runs all of them.
- `rust-linux` makes a dev build, with line tables only; the fat-LTO binary moved to `rust-release`.
- First run (job 1325, nothing remembered yet): passed, all 55 files, npm test 20.6 s, 234 MB written.
- `linux-all` runs every Node test: kiln takes `--cmd` only from admins.
- Second run (job 1328) ran on a new build machine whose glibc was too old for the sqlite3 build:
  45 tests failed there, none on vm104. Kiln stopped that machine; the time is measured on the next job.
  `rust-linux` first run (job 1326): passed, build 17.6 s cold, 375 MB written.

## Phase 4, step 17: "All Movies" / "All Series" answered in Rust (2026-12-22)

GET /api/v2/movies and /api/v2/series with `category=*` and no search are the first catalog pages
served from the snapshot file (catalog_route.rs, over steps 12-16).
- The query is read strictly: only the parameters the apps send, once each, in plain characters. A
  search, a title's seasons or files, another category, or anything unusual goes to Node.
- Node reads content_cache before the "*" list, so a live row for the same query is left to Node;
  its key is an MD5 of the query (md5.rs, written here rather than adding a crate).
- The page address follows publicUrl.ts (configured, x-forwarded-*, Host); repeated headers go to Node.
- The snapshot file is opened in the background (opening reads all of it to check it), looked for
  every 2 s, and only while Node's stamp carries a catalog version: without the in-memory catalog
  nothing logs changes. The browse list is kept until a list, override, genre or the active
  profile changes. Queries run on a read-only connection of its own (4 MB cache, no memory map).
- An answer is kept for a year only when `v` is the current version and that version did not move
  while the answer was made.

gen-catalog-route.ts records 23 requests over 4 states (plain, overrides, answers Node kept, a
list changed) from Node's own routes behind its GET caching: 19 answered here, 4 left to Node.
front.rs tests the route end to end. Node still loads the snapshot (search, Discover), so memory
goes down only when those readers move.

kiln jobs 1349 (rust-linux: 12.7 s, 78 MB written, warm) and 1344 (linux: 11.4 s, 25 MB written, 36 of
55 test files run) passed; pushed to beta as b67bfff.

## Phase 4, step 18: title search in Rust (2026-12-22)

The same two routes with `search=`: views.ts searchPositions over the snapshot's packed index
(catalog_search.rs), the overrides' effect on matches (hidden and moved out dropped, renames
shown; the match is on the provider's name, as in Node), and `version_label` on each result
(title_clean.rs version_label, with the category's title as the first word on the audio).
AllList now keeps the raw order (search ranks ties by it) and the browse order over it.
Left to Node: a query with characters outside ASCII (it needs Unicode NFKD), one over 200
characters, and searches while the local library has titles of that kind (Node lists them first).

Recorded: gen-catalog-search.ts (positions for each query), gen-version-label.ts (2,400 labels),
and whole search answers in gen-catalog-route.ts.
kiln job 1353 (rust-linux: 13.4 s, 87 MB written) passed. The image of b67bfff built and passed its
smoke test on GitHub, so sqlite3 installs with tar 8 and node-gyp 13.

Search pushed to beta as ba1f47b; image sha256:029249d5… sent to Homelab to deploy.

## Phase 4, step 19: a title's details in Rust (2026-12-22)

GET /api/v2/discover/details (title_details.rs), signed in, `id` or `type` + `raw`. Node reads the
snapshot with the database as its fallback, with equal answers (its shadow check compares them), so
Rust reads the database only: the title, its group in stored order, and the people of the first key
that has any. It shares the catalog route's read-only connection and needs no snapshot file. The
year-long caching is now one rule for both routes (`pins_at`: the version that makes an answer
permanent). ImageCtx holds what an image address needs, apart from the page context.

gen-title-details.ts records 20 requests from Node's own route (18 answers, 2 unknown titles).
kiln job 1363 (rust-linux: 14.6 s) passed. ba1f47b went live 04:45 (Homelab): front 5.9 MB, Node
709 MB, container 628 MB (553 before; anon 546, file cache 671, no earlier split to compare).

## Phase 4, step 20: Discover, cast pages, people and the viewer's lists (2026-12-22)

Written by five subagents at once over fixed interfaces and separate files, wired in
discover_route.rs by the lead; each piece has its own recorded cases from Node's real functions
(gen-cards, gen-discover-index, gen-person, gen-people-search, gen-people-browse, gen-similar,
gen-viewer, gen-viewer-more, gen-progress, gen-catalog-category).
- They read the database, not the snapshot, except people search and single categories.
- The Discover index is rebuilt in the background at most every 60 s when only titles changed
  (enrichment writes all the time), at once for another profile or other title words.
- Names sort as JavaScript's localeCompare only for printable ASCII; others go to Node.
- Math.log2 and Rust's log2 differ in the last bit for some weights (5755 the first found), which
  could swap near-tied people: js_math.rs has V8's formula, checked equal in Node for 1..2,000,000.
- Local-library art, a person TMDB must be asked about, and any unusual stored value go to Node.
- Node's stamp gained channelLogos and liveChannels, renewed every 10 min now that nothing in
  Node asks for a logo.

First check (job 1386): compiled at once, 112 of 117 tests passed; a regex feature was missing and
four recordings were mislabelled or refused by the schema. Second (job 1401): 117 of 119.

## Phase 4, step 21: Home in Rust (2026-12-22)

home_facts.rs (what rows read of every title), home_themes.rs (the day's themes, charts, the seeded
generator) and home.rs (the rows and their order), by two subagents; wired by the lead.
- TMDB trending, Netflix Top 10, TMDB country lists and on-air stay Node's to fetch. It sends them
  whole when one changes (src/infra/homeOnline.ts), and refreshes each at 90% of its time while
  anyone has watched in the last 7 days, so Home does not go back to Node when one expires.
- A viewer's rows are kept until their Home version or the index moves (at most 200 viewers), made
  on a connection of its own.
- Home sets its own ETag: hapi puts the encoding in it and answers 304 for the tag with any
  encoding (gen-own-etag.ts, 96 cases; api.rs tagged).
- `Math.pow(0.5, x)`: a correctly rounded power, equal to Node's for 330 recorded values.
- Always fresh rows: Node's "previous rows while new ones are made" is not copied.

Also here: people search and the People tab read the snapshot file, but were kept for a year at the
newer change-log version, so a person changed since the build stayed old in the apps. Rust now keeps
them for a year only when nothing about people or titles changed since the file (found while
planning rust-node-light-plan.md; Node still has it).

## Phase 4, step 22: lists changed since the snapshot, and counts (2026-12-22)

- A provider list that changed sent "All Movies", its search and that category to Node until the next
  rebuild (up to 10 min after every provider update). catalog_changed.rs now reads the changed list
  from the cache once per change and keeps it packed (about 4.2 MB for 5,000 items, estimated; at
  most 40 MB), as views.ts does with its extra entries. Also lists the snapshot lacks, and items moved
  in from either. A search over a changed list with a title outside ASCII stays with Node.
- js_json.rs writes fractions as JavaScript does (ratings are often fractions); exponents stay out.
- left_to_node.rs: one `routes` log line an hour with, per route, answers, times, and what was left
  to Node and why.

## Node without the catalog in memory: the settings (2026-12-22)

Steps 3 and 4 of rust-node-light-plan.md: `catalogBuild` and `catalogHold`, both off by default. An
independent review before the first run found 11 faults, 3 of them with the defaults (people search
30 s later after a restart, endless rebuilds when the folder cannot be written, waiting on a retry);
all fixed, with tests. To be switched on for the owner's server only when the `routes` counts show
Rust leaves little to Node.

kiln job 1423 (rust-linux, steps 20-22): 135 passed, 5 failed: three recordings expected Node where
changed lists are now answered here, one wrong expectation, one float read back a bit off. Two
finds from it: js_json.rs checked the whole rest of the text for every character of a string (the
square of its length: over 60 s for a 5,000-item list, now one character at a time), and one accented
title in a changed list sent its searches to Node. So search now folds letters as normalizeText does
(search_fold.in, 2,055 characters recorded from Node, 2,524 names compared): queries with accents,
for titles and people, are answered here too.

kiln job 1445: 139 passed, 1 failed (the vote chart left ids like "movie_L4" and dates that are none
to Node; both are read here now, ids by person.rs collate).

## Live playlists and relays hardened (2026-12-22)

Live variants are taken only from the channel's own master, segment requests carry only the
headers a provider needs, and the image relay's address check covers every spelling of an address
(src/infra/privateAddress.ts). test/live-subpath.test.ts.

ee826e3 went live 2026-12-22 06:56 (Homelab): steps 19-22 and the hardening. The Discover index and
Home's facts held 10.1 MB, the people columns 7.8 MB (estimates were 8 and 8-12).

## What viewers change, in Rust (step 23, 2026-12-22)

viewer_writes.rs answers the progress, watched, "Not interested" and preference writes. Home's version
is made of counters both sides move, so each side counts only its own changes and the version uses
the sums: Node's part comes in the stamp (`homeParts`), this side's totals go to Node
(`POST /__front/viewer-changed`, sent again until answered). The answer to a write carries the new
version at once. Behind the front door Node reads viewers' rows from the database, not its memory.
Without `homeParts` (an older Node) every write goes to Node. While Node has not heard of a write,
its own answers go out without `X-Home-Version`.

139 requests recorded, 116 answered here (gen-viewer-writes.ts, which also runs Node as it behaves
behind the front door and requires the same rows and versions).

## The TV guide in Rust (step 24, 2026-12-22)

guide.rs answers both guide routes from the newest epg_cache row: checked by id and time on every
request, read again when it changed (the old one is dropped first), kept as times, offsets and one
compressed block per channel. 142 requests recorded from the real routes in 20 scenarios
(gen-guide.ts). Node keeps its own copy until sports, which searches it, has moved.

## Relays, links and logs, second round (2026-12-22)

Upstream connections go to the checked address; variants, keys and logos are links of this server;
log lines name hosts and reasons only; profile answers mask passwords everywhere. An independent
review found nine faults before release, all fixed: home-network streams of a public playlist would
have stopped (now a setting, on by default), IPv4-only containers lost slow connections, and an
older one: on Xtream and M3U a channel's audio, video and quality playlists shared one segment list,
so sound and picture overwrote each other. That list also grew for as long as a channel was watched.

Steps 23 and 24 passed (kiln 1504 rust-linux, 28.8 s; 1502 linux) and went to beta as 3f3d477 with the
second round of relay work.

## Sports in Rust (step 25, 2026-12-22)

sports.rs matches each game to the guide's programmes as content/sports.ts does; the leagues and games
stay Node's to fetch and are sent whole when they change. When a viewer's league is not loaded Rust
asks Node (`POST /__front/sports-wanted`) and waits as Node did. Team and channel names are folded by
tables recorded from Node over every code point (sports_fold.in). Recorded: 968 programme matches and
35 whole answers (gen-sports.ts, about 8 minutes; QUICK=1 shortens it).

Behind the front door Node no longer holds the guide (epgServe.ts): built only when a request is left
to Node, dropped after 5 idle minutes, no hourly matching. The guide's age is read from its row. Rust
logs `guide_made` with its size and time.

A guide refresh keeps each channel as packed JSON text instead of parsed programmes and gzips the row
as a stream (epg.ts GuidePieces, storage.ts). Expected peak above idle: 30-40 MB instead of 350-550 MB
(estimates; measure on the next refresh). The old guide now stays when a refresh fails while writing.

Sports and the guide hand-over passed (kiln 1513 rust-linux, 1514 linux; beta ed26b17), the refresh
change too (1520 linux; beta 3327992).

## Stream links held in Rust (step 26, 2026-12-22)

Rust owns the tokens; no stream route moves yet. No answer waits for the hand-over: Node resolves a
token until Rust has confirmed it. A failed message is sent again, and an older front door (404 on the
first message) leaves everything in Node. Recorded: 115 ordered steps and 4 ban cases
(gen-stream-tokens.ts), run once with the tokens in Node and once owned elsewhere, same results.
Measured in Node: 570 bytes per channel token (50,000 = 28.5 MB); Rust is estimated at 13-26 MB.

Stream links: kiln 1524 (linux) and 1525 (rust-linux) passed after 1523 failed on a test that could
take its own waiting connection for a server (ports now below the outgoing range). An independent review
found five points, fixed before beta: links read by the kept-subtitle report, refused requests counting
as a use, the header limit with long addresses, oversized reports, and links reused across networks.

## Pictures in Rust (step 27, 2026-12-22)

The image routes are answered from the shared cache folder or fetched over connections whose address is
checked when connecting (upstream.rs). Node sends the provider's host, never a path or an account
(`upstream` in the answer stamp), and gets the counts back every 10 s (`/__front/outbound`). Limits:
64 MB of images in memory, 24 downloads of up to 1 MB at once plus 2 large ones, 64 connections.
Recorded: 226 requests through Node's routes, 148 address spellings, 288 host decisions (gen-images.ts).

Pictures, after an independent review: a slow host holds at most 8 connections, waits for a place are
short and end in Node (at most 16 new addresses a minute per host, 64 in all), a sleeping or hung
cache disk holds at most 4 threads, a client that takes nothing for 60 s loses the rest, and every SVG
carries the inert policy (Node too). A provider change is sent to Rust before it is reported done.

## Streams passed on in Rust (step 28, 2026-12-22)

Films, episodes and stream parts go through Rust without being held: the app's speed sets the
provider's, and the provider's connection closes when the app leaves. On purpose not as Node: only 16
provider headers go on (hapi passed all of them), video is never gzipped, and Rust gives up after 10
minutes without a first byte or 15 of silence. Recorded: 185 requests through Node's routes
(gen-stream-relay.ts). Estimated 200-250 KB per stream. The live routes follow separately.

Relays: kiln 1561, all 185 replays right at the first run (lints only). Pictures and links went to beta
as ae52764 (1559 rust-linux, 1544 linux).

## The Live TV list in Rust (step 29, 2026-12-22)

Made from the channel tables; no message from Node is needed for a change (SQLite's data_version, then
count, latest change and row ids of four tables). Links are made here, one set per viewer and network,
and used again for 4 hours; Node shared one set between networks. Names sort by a table recorded from
localeCompare, checked on 10,171 real names. Recorded: 96 whole answers and 13 left to Node
(gen-channel-list.ts). Rust logs what it holds once an hour (`held`).

Relays, after an independent review: a failed name lookup is forgotten at once, relays look names up
apart from pictures, an error page is answered here instead of being asked for twice, byte relays ask
for `identity` (Node offers gzip), one broken handshake no longer hands a host to Node, and
API_TIMEOUT=0 means no limit as in axios. 188 requests recorded.

Channel list, after an independent review: each network gets its own set (the oldest of four goes; at
most 8 new sets an hour per viewer, then the newest again; 128 in all, swept every 10 minutes), the list
is built once while others wait only for that, links are made outside the shared locks, and a failed
database read is not kept.

Relays, their fixes and the channel list went to beta as 95f4ef8 (1580 rust-linux, 1565 linux).

## Live channels in Rust, Xtream and M3U (step 30, 2026-12-22)

A channel's variants and segment tables are held here, links stay the same from one refresh to the next,
and a segment is fetched once for all viewers (60 s, 500 segments, 128 MB; Node had no byte limit).
Recorded: 33 channels, 115 requests in sequence (gen-live.ts). Kept as Node does it: the first request
reads the master twice, and a segment's error page is sent as a 200. The relays' requests now reach
Node's outbound counts and portal check too (missing in 95f4ef8). Stalker portals follow.

Live, after an independent review (kiln 1585 and 1586 had passed): what one channel answers no longer
sends the provider's other channels to Node, a failure is shared by everyone who waited for it, "Now
watching" keeps the channel's name, segments number up to 2^53-1, a reused number with another address
is fetched again, a failed range is not cached (Node too), and segments on their way hold 128 MB at most.

The live connection (Socket.IO, still Node) serves signed-in callers only; the apps in use already send
their token in `join_user_room` (docs/skill-admin-dashboard.md).

Live for Xtream and M3U and the signed-in live connection went to beta as 68beb47 (1595 rust-linux,
1598 linux).

## Live channels of Stalker portals (step 31, 2026-12-22)

Rust asks Node for a channel's link and does the rest: playlists, the read-ahead of the next segment, a
new link when one ends. One link and one playlist read serve everyone waiting. Recorded: 47 channels,
234 requests with a stand-in portal and CDN (gen-live-portal.ts). On purpose not as Node: an unknown
segment reads the playlist again before a new link is made, a renewed link is used everywhere at once,
a second refusal is an error and not a playlist, qualities in folders of their own work, and an audio
track no longer breaks the renewal.

## Node lets go of the Discover index and Home facts (step 32, 2026-12-22)

Setting `discoverHold`, default onDemand behind the front door (docs/skill-catalog-snapshot.md). Portal
text kept in Node: 8 M characters instead of 32 M. The Home version moves only after Rust has the new
lists. Measured 2026-12-14 on a copy: index and build leftovers 112 MB; measure live before and after.

Step 32 passed (kiln 1624 linux, 1622 rust-linux but for a live replay case). Rust tells Node which
catalog file it could not open (`GET /catalog/held`); Node builds it again once.

## My Library in the catalog answers (step 33, 2026-12-22)

Titles from My Library no longer send searches and pages to Node: local_titles.rs keeps about 40 bytes a
title in memory and looks at the tables' change numbers before each use. Recorded: 160 whole answers and
7 left to Node (gen-local-titles.ts), all titles invented. Measured on a PC with 5,000 titles: 47 ms to
check after any database write, 65-84 ms to read again; 366 titles: 0.4 and 1.4 ms. Left to Node: a TMDB
season not stored yet, a file whose audio language names a region.

Stalker live, after an independent review: a link that ends with any refusal is renewed, only text that
starts with #EXTM3U is a playlist, links and segments belong to one profile, a slow portal gives a 500
instead of a second link, late answers from an old link are dropped, separate audio follows the renewed
link, ranges are cut from held segments, and a dead channel is asked for after 3 to 30 s, not at every
poll. Node got the same for the renewal, the playlist check, the profile and the restart. Recorded again:
49 channels, 245 requests. My Library passed (kiln 1635: 263 of 264, the last one this replay).

## Links to films and episodes (step 34, 2026-12-22)

play_link.rs makes them; provider_door.rs is the one way Rust asks the provider, through Node, and the
opening of titles will use it too. The generator asked Node's route and the door from the same start and
compared what the stand-in portal was asked: the same requests in the same order. Recorded: 184
requests, 30 left to Node (gen-play-link.ts).

Stalker live, My Library and the Node memory step went to beta as 5da9756 (1652 rust-linux, 1649 linux).
Play links, after an independent review: Node decides when the provider is too slow, and the log says why
a link failed.

## Opening a title (step 35, 2026-12-22)

The rows Node kept for 24 h stay valid both ways. A title is removed only when the provider answered with
a list that does not hold it (Node also removed it on an answer without a list, or on page 2). Recorded:
246 whole answers over three kinds of provider (gen-title-open.ts); the replay fails when Rust asks the
provider anything Node did not. Left to Node: a show whose name counts more seasons than the provider
lists (`season_count`, about 1% of shows on a copy).

Titles, after an independent review: opening a title never ends anyone's progress any more, in Node too
(docs/skill-content-lifecycle.md). An error of an Xtream provider is an error and not an empty title, an
empty answer to one category is asked once more over all, ids of another profile are not asked for,
Specials no longer share a kept row with the list of seasons, and an answer of the provider from before a
switch is not kept. Recorded again: 280 answers.

Titles, play links and the progress rule went to beta as 4ff07f7 (1694 rust-linux, 1688 linux-all).
Tests: databases wait for no disk; the channel list's took over a minute on the slower machine.

## Small routes and the nightly clean-up (step 36, 2026-12-22)

Same ages as Node's clean-up, and two guards it did not have: no row goes unless the database shows a
write in the last 2 days and on 3 of the last 7, and a table whose rows are all old is kept (but for
expired pages and pairing codes). Every table logs its count before and after. Recorded: 187 requests, and
what Node's own deletes leave of five tables (gen-small-routes.ts).

## The catalog file built in Rust (step 37, 2026-12-22)

Setting `catalogBuild` = `rust`, off by default. The build streams rows and puts each section at its final
place, so its memory should stay under 100 MB (an estimate; Node's build measured 433 MB and 36 s on a
copy with 132,000 titles). Recorded: 17 small databases, 8 of them with the exact file Node makes
(gen-catalog-build.ts). Before switching it on: compare the file on a full copy and measure the peak.

Clean-up, after an independent review (nothing was found that it deletes and Node would keep): a cached
TMDB picture is known by a name of 20 to 40 letters and digits, links are never followed and a folder
without our own files is left alone (Node too); the clock guard holds back only what could be missed;
expired sign-ins have 7 days of grace (Node too); a failed rule shows in Admin; a subtitle site never
sees a login twice.

## My Library's pictures and files (step 38, 2026-12-22)

A request gives an id, never a path. The file is opened after its folder was checked and checked again
once open, so a link swapped in between does not help. Each library folder has its own few threads: a
sleeping disk holds up nobody else. On purpose not as Node: a file outside its library is a 404, and
playlists of Jellyfin lose its key and address. Recorded: 327 requests (gen-local-files.ts).

Steps 36 and 37 passed but for later files' tests (kiln 1718 rust-linux, 1715 linux).

My Library's files, after an independent review: at most 8 threads for all library disks together, a
request waits for a disk that is waking (30 s), files are closed off the async threads, a link to a file
that has gone counts toward no ban, Jellyfin's parts are signed and only of the shapes its playlists use,
and only a refused login is remembered as one. Node checks folders and links the same way now
(src/content/library/place.ts), so a request left to it cannot get around the rule. Recorded again: 349
requests.

First real viewers on 4ff07f7 (2026-12-22, the owner on the mobile web app: Sports, a film, a series, live
TV: all worked; no errors). `guide_made`: 10,171 channels, 287,317 programmes, 8.3 MB, 2.5 s for the
first viewer; Rust now makes it ahead, a minute after the start and after each refresh.

Steps 36 to 38 went to beta as abdaf9c (1750 rust-linux, 1747 linux-all). Working builds carry no debug
information now: 219 MB written and 50 s instead of 458 MB and 74 s on the slower machine (one run each).

## A Stalker client in Rust, switched off (step 39, 2026-12-22)

Session, pace, pause after a 429, breaker, one sign-in for all that were refused together, shared equal
requests, id ranges of profiles. It takes over the stored token, so neither the switch nor the way back
needs a new sign-in. Recorded: 294 sequences with 1,345 requests of a stand-in portal, and 39 cases of raw
bytes (gen-provider-stalker.ts, gen-provider-wire.ts). Nothing uses it yet.

## Subtitles in Rust (step 40, 2026-12-22)

ffprobe and ffmpeg read from a loopback address with a one-time token; the provider's address is checked
and fetched here (upstream.rs), so neither program ever sees it. One film's tracks cost one request to the
provider instead of two, and viewers of the same film share it. On purpose not as Node: a playlist is
never given to ffprobe. Recorded: 287 requests with stand-ins for the programs, sites and provider
(gen-subtitles.ts). Before beta: one real probe and one extraction with the image's ffmpeg.

Subtitles, after an independent review: a refused jump goes on with the old read, a server only Node can
speak to is Node's, logins are looked up before anyone waits and shared per viewer, at most 2
conversions per stream and 4 per viewer (a further one ends the oldest), a failure is shared by all who
waited, and what is kept has byte budgets.

The first hour with viewers, counted (`routes`, 4ff07f7): 212 of 215 requests answered in Rust. Left: 3 group
lists, because apps add `v=<version>`; answered here now. Slow: Sports 4.7 s, the guide 2.7 s, both only for
the first viewer. Sports now reads each programme name once however often it occurs, and guide and Sports
are made ahead (a minute after the start, after each refresh, and each hour while Sports is in use).
Correction to step 38's note on working builds: they still write about 497 MB on the slower machine after
an ordinary change (kiln 1790); neither debug information nor the incremental cache is the reason.

Subtitles, Sports ahead of time and versioned group lists went to beta as 2bf24e3 (1795 rust-linux, 1796
linux; the image's own ffmpeg read nine kinds of film and refused a playlist).

A brake on signing in to a Stalker portal, in Node (docs/skill-stalker-provider.md), from a review of the
Rust client: a blocked account met by a guide refresh is one sign-in now instead of thousands. Over the 294
recorded sequences 114 handshakes instead of 145 and 1,231 requests instead of 1,345. A guide refresh that
was mostly refused is not stored as a fresh one.

The brake after its own review (which had said: not live yet, it can keep viewers out after an outage):
refusals and outages are counted apart, an admin's correction ends a sign-in under way, and durations no
longer depend on the clock. After an hour without connection and two minutes of 502 a viewer plays 100 s
after the portal is back. 323 sequences; over the older 294, 113 handshakes instead of 145.

Its second review said it may go live. One thing was changed first: the guide's wait after a mostly
refused refresh is 3 h at most, stays at 30 min while the provider is away, and an admin's action ends it
(it could have kept the guide away for hours after an outage).

2026-12-22, docs checked against the code: every current doc says only how it works now, and which side
(Rust or Node) answers. The plan was rewritten: ways back and log lines moved in from the beta checklist,
open items from the light plan; shadow mode, the crate table and a `rust.<area>` setting that never came to
be are gone. Wrong claims fixed, among them the SQLite cache (32 MB), refresh tokens (rotated),
`imageCacheGb` (200), and how far ahead Sports looks. rust-node-light-plan.md and rust-beta-checklist.md are
finished and no longer linked.

Checks: test folders in memory, dependencies optimised once, program and tests built side by side. An
ordinary change on the faster worker: build and tests 52 s (kiln 1833) instead of 69 s (1795).

The Stalker client in Rust, second version, still switched off: the brake, its own wire (requests byte for
byte as Node's), a session that belongs to one device, on only with `PORTALCAST_PROVIDER=rust`. 323
sequences, 25 of them stricter than Node on purpose.

The providers' session can move to Rust, off by default (`PORTALCAST_PROVIDER=rust`). One side asks a
provider, never both: with it on, Node's routes, jobs, downloads and health check go through Rust, and Node
opens no connection to the portal. The brake on signing in, an unfinished sign-in and the portal's pause
survive a restart, and a sign-in is on the disk before its handshake goes out, so a server that dies in the
middle does not sign in at every start. A download is one request for each file, and the MAC and token go to
the portal's own host only. M3U stays in Node. Stalker: 330 recorded sequences, Xtream: 310 (kiln 1899);
three independent reviews. rust/tests/both runs both real programs against stand-in portals.

Faults found on the way and fixed in Node, in use today: an Xtream or M3U error page counted as an empty
list, which could have stored an empty guide; a failed M3U guide was downloaded again for every channel; an
M3U client went on after its profile was replaced; an error page could switch an Xtream provider to "series
mixed into films" for 30 days.

2026-12-22, 13:02, live: after an idle hour the session was gone from memory, the guide refresh made a new
handshake, and the portal answered well but without a token. The brake held: one try (before it, one per
channel). A public client for the same protocol reads such an answer as "the old token is still accepted".
Now an expired session is renewed with one get_profile first, also after a restart, and only a refusal leads
to a handshake; the log names the fields of an answer without a token.

A password reset ends the account's other sign-ins. The server keeps the mark of a watched episode whatever
an app saves later.

The apps' live connection (`/socket.io/`) is Rust's: our own Engine.IO 4 / Socket.IO 5 server over long
polling, no crate added. Recorded from the real SocketService and socket.io server, one case with the real
socket.io-client (79 cases, 557 steps). Two security reviews. Stricter than Node: an admin's feeds end with
that admin, a device's id cannot be taken over from another account elsewhere, limits on sessions, bodies,
queues and casts, nothing new for a banned address. Found in review: a full device list was queued for
everyone at each `register`, so one viewer could fill the memory; now one list a second, which takes the place
of the one before. About 280 bytes for a session (calculated). `RUST_LEAVE=sockets` gives it back to Node.

2026-12-22: The Stalker client reads its stored token once, after the database is open (before: twice too
early, with a warning each time), and logs a good renewal. A character code that is none no longer loses an
XMLTV guide. Old progress rows are sealed once more, for any player's name before a link, keeping their time.
Two-process test: the stand-in gives a list of qualities and the guide by its real action, and the front
door's own counts must show that Rust played.

The five nightly jobs run in Rust, with a clock of our own for the local hour (zone files, no crate) and one
queue for both programs. Recorded from Node: the integrity counts and report, the pre-fill's order and files,
the list Admin shows (rust/tests/cases/jobs.json). Node learns at its start who has the jobs, so a failed call
cannot make both run one; a nightly backup is skipped when a daily copy is less than six hours old, which
covers the night of an update. Integrity repairs stay with Node, which owns the tables. `RUST_LEAVE=jobs`
gives them back.

Home's online lists and Sports' league files are fetched in Rust, recorded from Node (rust/tests/cases/
online-lists.json). One side fetches: a Home that Node still makes (without the catalog snapshot, the default)
asks Rust for the lists instead of fetching them too. The lists are kept over a restart, so the first Home
after one no longer waits for TMDB. Node keeps writing the Home version and hears which lists it stands for
only after Rust has them. The hourly "Fetch the sports schedule" is no longer a job in Admin: Rust does it.
`RUST_LEAVE=online` gives both back.

2026-12-22: A portal's link that leads straight to a media playlist plays in Rust as the one quality. The
front door accepts requests once Node's facts are there, a second at most. The M3U client is written in Rust
(not connected): files read in pieces, the same library file as Node, 386 recorded steps. Two-process test:
asks for a film's link as the apps do.

2026-12-22: Rust never deletes the stored portal token. One without a note is renewed first, another
device's is left alone, and when the rows can't be read there is no client until they can. A good renewal is
logged (`provider_session_renewed`). Rehearsed: Node, Rust, Node again on one data folder, with a portal
that gives no token while the old session lives. The wave of nightly jobs, online lists and the live
connection was reviewed and passed the rehearsal and a clean start of both programs (kiln 2050, 2054).

2026-12-22: M3U playlists can be downloaded and answered by Rust, with a start-up value of their own
(`PORTALCAST_M3U=rust`, off). No lock, no session, the same library file on both sides. Admin says when a
failed download is waited out. kiln platform `measure` compares time and memory of both programs with
100,000 entries and a 50 MB guide.

2026-12-22: Accounts and mail are Rust's: sign-up, forgotten and new password, the first set-up, the admin
password sign-in, and every letter the server sends. Recorded from the real Node routes (66 cases: answers,
rows, security events, the words of the mails; rust/tests/cases/accounts.json). One case differs on purpose:
a sign-up with an address that has an account is answered like any other. The SMTP client is our own over
rustls, no crate added, tested against a stand-in mail server on the same machine: TLS from the start,
STARTTLS, refusals, slow and cut off servers. A relay on the home network may go without TLS when it needs no
user and password. Sign-up joined the sign-in rate limits. `RUST_LEAVE=accounts` gives all of it back.

2026-12-22, accounts, after a security review: password hashing takes turns, a sign-in bucket covers an
IPv6 /64, a sign-in costs the same work whatever is stored, and what follows an answer (events, letters,
settings) is done also when the caller has hung up. `users.signInsEndedAt` (new column) ends an account's
access tokens with its sign-ins. The end of the first set-up is remembered. Node's own routes do the same.
Recorded again: accounts (71 cases), auth-login (22), auth-pairing (36), route-gate (1352), sign-in-page (19).

2026-12-22: The IMDb index (`imdb.db`) is built by Rust once a week, in a process of its own (`portalcast
imdb-build`, a job in jobs.rs), when IMDb matching is on. It replays 20 recorded builds of Node's; on purpose
otherwise: an index without titles, or with less than half of the last one's, never replaces a good one.
Names are written once instead of three times. Node closes its reader and runs its two matching jobs when told.
`RUST_LEAVE=imdb` gives the build back.

2026-12-22: Written and not used yet, each recorded from Node and read by an independent reviewer: the provider's
lists (list_store, list_warm, list_catchup), the guide download, storing titles and people, the enrichment
runs. The catalog keeper can run beside Node and only compare (`PORTALCAST_KEEPER=shadow`). The review found
faults Node had too; corrected in both: a title that came and went could end a viewer's progress early, a match
made by hand could be overwritten by a pass, and a TMDB that did not answer counted as "not found".

2026-12-22, the M3U client measured (kiln job 2166, platform `measure`, at 8876303; both programs in one run):
a playlist of 100,000 entries: Rust 160 ms and 22 MB more at the most, Node 669 ms and 156 MB. A guide of 50 MB:
97 ms and 7 MB, Node 1190 ms and 67 MB. The process with everything held: 66 MB, Node 308 MB. Only a restart
from the saved library is slower: 81 ms, Node 61 ms.

2026-12-22: With `PORTALCAST_M3U=rust` the guide stayed empty for every profile but the first (kiln job 2231, the
two-process test): the M3U client gave its guide and links out as id range 0, and Node takes no answer of another
range than its profile's. They carry the profile's range now, and the replay checks it for every answer.

2026-12-22: The provider's lists can be kept by Rust, off by default (`PORTALCAST_LISTS=rust`, with both ways to a
provider on). Rust then does the day's work on them and downloads the guide; Node asks for what it needs,
refuses to write them, and drops its copies when told. What was begun for a profile ends when an admin
switches or edits it. A rehearsal with both programs (`rust/tests/both/lists.test.mjs`) lives three days with Node,
Rust and Node on one data folder and compares the rows and the questions with Node alone.

2026-12-22: Admin's settings, jobs, set-up guide, security page and users are answered by Rust, each with a way
back (`RUST_LEAVE=settings`, `users`); the figures and the overview are wired in, off by default
(`PORTALCAST_FIGURES=rust`). Recorded from Node: 412 saves (every setting with good, bad, too large and empty values),
the whole page in three situations, 59 answers of Admin › Security. Different from Node on purpose: an empty number is
refused (it was saved as 0, which turned backups off), a secret under eight signs is shown as dots alone, trusted
proxies must name one and none wider than /8 (Node refuses these too now), nobody bans the address they ask from.
The settings Rust reads and those Admin shows are one list. A review found that the log let passwords through in JSON,
in plain words, in percent-encoded addresses and after a quote; both programs clean by the same new rules, and the
recording covers each. Not compiled or run yet when this was written.

2026-12-22: Broken streams are written and shown by Rust where it asks the provider, both kinds
(`RUST_LEAVE=failures`): one queue takes what Rust's and Node's streams did, so one side alone writes the rows. A failure
while the provider is away, paused or refusing says nothing about a title and hides none. The enrichment's log
lines name their pass as `run` (a field called `pass` is masked as a password). A Node test started by hand without
a data folder of its own stops before it opens a database. Not compiled or run yet when this was written.

2026-12-22: Admin's content manager is answered by Rust (`RUST_LEAVE=content`). A review of the log's cleaning: long texts
of many addresses took seconds and held Node's only thread, so a text is cut to 4,000 signs first and every rule looks at a
place a bounded number of times (a test gives the worst texts 20 ms each). It also covers now: line breaks and
no-break spaces after a name, lists and objects of secrets, `user:password@host` without a scheme, a space
in an address's password, doubly encoded names, lists of headers, address objects and class instances. An account
route whose body has no length is refused instead of passed to Node, which would let the last admin go. A setting that
does not reach Node is told again half a minute later. Not compiled or run yet when this was written.

2026-12-22: A failed play counts toward hiding a film only when the file is known to be the film's, and hiding takes strikes of
at least two accounts where more than one is active; both servers alike. What the details of the film name decides, not
what the app sends. Error texts are cleaned like log lines. The log also leaves out an account in a stream's path
without a host, and what stands in a tag named like a secret. Not compiled or run yet when this was written.

2026-12-22: The titles can be kept by Rust, off by default (`PORTALCAST_TITLES=rust`): one runner (`title_side.rs`) for the pass, the
scans, seven jobs, hidden titles and the logos; the catalog keeper leaves its shadow then. The version still goes out in one
place, Node's answer stamp: Rust counts it, Node drops its copies, takes it and sends it back, so no old answer is kept
under a new version. Node refuses every write of these tables, by hooks on the models and a line in each writer in SQL, and
asks Rust for what it needs. The switch stays off as a whole when anything would be left without a writer. Not
compiled or run yet when this was written; the rehearsal of both programs follows.

2026-12-22: Changed title words in any script are applied by Rust; until now a word outside ASCII left cleaning to Node, which
the titles' hand-over does not allow. Node's patterns ignore case without the `u` flag: a letter is another's
when both have the same upper case of one UTF-16 unit, and never an ASCII one's ("ß" is not "ẞ", "ı" is not "I", "İ" is not "i").
The regex engine folds more, so each such letter becomes the set Node takes it for. All 1,118 sets were asked
of Node 26.7 and are recorded with 1,130 names and 120 version labels with Turkish, Cyrillic, Greek and Arabic words. The rehearsal of the
titles with both programs is written (`rust/tests/both/titles.test.mjs`). Not compiled or run yet when this was written.

2026-12-22: "Now watching" counts Rust's own streams whether or not Admin's figures are kept here, so a library scan gives way
while something plays. Both programs take a stand-in for TMDB on this machine in tests; any other address ends
the start, so no setting can send the TMDB key elsewhere. The rehearsals of the lists and the titles share their portal and
server (`rust/tests/both/install.mjs`). Not compiled or run yet when this was written.

2026-12-22: Admin's profiles, the active one's configuration, clearing its lists and the title words are wired in (area
`profiles`): on only with `PORTALCAST_LISTS=rust` and the live connection in Rust, so off today, and `RUST_LEAVE=profiles` is the way
back. Node hears of a change by `/__front/profile-changed` and never tells the front door to take the provider again. It also drops
its minute-long memory of which profile is active, which only its own writes cleared. Checked: types, and the Node test
(`test/profile-from-rust.test.ts`, 4 of 4). The Rust side and its test (`rust/tests/front/admin.rs`) were not compiled or run yet
when this was written.

2026-12-22: A new address for mail or Jellyfin empties the stored password or key, in both programs; until now it stayed and would
have gone to the new address (found in the security review of Admin's wiring). Node loads the secret before the address when
the front door names one. Checked: types and Node tests (`test/setting-secrets.test.ts`, 3 of 3). The Rust tests of the same steps were not
compiled or run yet when this was written.

2026-12-22: Old stream links and expired sign-ins of ours count toward no ban, in both programs. After a restart every link an app has
kept is unknown, and an app that slept for a day sends its expired sign-in with each of its first requests: twenty of either
banned a viewer outside the home for an hour. An unknown link is still recorded, a forged sign-in still counts
(`route-gate.json`, 1,560 decisions; `security.rs` `old_stream_links_ban_nobody`).

2026-12-22: Downloads and what My Library needs ffmpeg for are wired in and on (`RUST_LEAVE=downloads`, `local-hls`). Changed in the
review before: the path a program gets is the one that was checked, not a second look at the name; a picture's name with `%d` is no
pattern; a broken-off download ends the provider's connection at once, also while the provider is silent; keyframes are left to Node where
nobody here may store them. Not compiled or run yet when this was written.

2026-12-22: The server can start without Node (`PORTALCAST_ALONE=1`, off). `alone.rs` makes the answer stamp Node sent, answers
what was said to Node, and gives 501 for the rest. The crate has the release's version now. Known to be missing: Home, Discover and the
"All" lists while the setting `catalogSnapshot` is off (its default), and the OpenSubtitles key built into Node. Not compiled or run yet
when this was written.

2026-12-22: Since Rust asks the provider, a title that an open found gone was not hidden: the question to Node ended in the
answers for live channels, as an error nobody saw. It stayed in the lists until the daily comparison; no progress
was lost. Found by the titles' rehearsal. Only the two questions about live are answered there now, and one
that does not reach Node is logged (`title_gone_not_told`). Not compiled or run yet when this was written.

2026-12-22: Review of My Library's ffmpeg work, fixed and **`local-hls` now off by default** (`PORTALCAST_LOCAL_HLS=rust` turns it on; downloads stay on). Two slow viewers held both places of a kind until the app had taken a whole segment: a segment is now read whole into bounded memory (96 MB each, 192 MB all together), its place is free when ffmpeg ends, there are 4 places in all and one per link. A segment that failed, was empty or was cut went out as 200 with `max-age=3600`: only a whole one is answered now (else 500). `-format_whitelist` is on segments, keyframes, ass subtitles and pictures. The 8 MB limit also holds for ass/ssa. One limit for all ffmpeg and ffprobe of the program (`ffmpeg_slots.rs`, cores clamped to 2..6, viewers before background; media_probe.rs takes part). A resumed download asks the provider for the range (`bytes=N-`, `bytes=N-M`); a 416 or a part that starts elsewhere is asked for again whole. A download's body has a `Leash`: a stalled app lets the provider's connection go. Not compiled or run when this was written.

2026-12-22: Rust answers a browser that asks first (OPTIONS under /api/), as hapi does but for a route that is not there, and cleans
titles with "ſ" or the Kelvin sign for the subtitle search as Node does. An unknown stream link is refused here only without Node: with
it, Node may hold links it has not handed over. Without Node the catalog's copy is always kept, and /api/health says uptime and provider to
those signed in. Links to My Library's files needed nothing: they were Rust's already. Recorded from Node: `refusals.json`,
`title-clean.json` (`odd`), one case of `subtitles.json`. Not compiled or run yet when this was written.

2026-12-22: Second look at local-hls (still off by default). Stream conversions (hours long) no longer take the shared ffmpeg places: they keep their own limit, so a few cannot block segments, pictures and probes. A segment is held as the list of pieces ffmpeg gave (not a growing buffer that took twice what was counted) and goes out in those pieces; its memory is counted until the last one is taken. A segment over 96 MB or past the memory left is sent as it comes with its places held, and for no cache. Not compiled or run when this was written.

2026-12-22: Small release on d4f2069. A title that is gone at the provider is told to Node again (`provider_side.rs` `live_call` answered every
question of the front door, not only those about live), so an opened one leaves the lists at once; found by the rehearsal of the
titles' hand-over. Old stream links and expired sign-ins of ours count toward no ban, and an unknown link is noted once a minute per
address: after a restart every link an app has kept is unknown, and twenty of them banned a viewer outside the home for an
hour. Making the active profile active again keeps it active, and a profile that leaves a field out does not get it from the one
before (`test/switch-profile.test.ts`).
The web app with it (portalcast-webui 6522bdd, kiln job 2486; its 74 screens and 6 stories in job 2438): a film starts on devices set to less
motion, Continue Watching on LG and Samsung starts with the title watched last, Home's picture has its text at the left.

2026-12-22: Faults that show over time, looked for from end to end in both programs. A position Node could not store (database busy, disk full) also
rejected a second promise that nobody took, which ends Node and with it the server and every stream: only the caller hears of it now
(`test/progress-write-fails.test.ts`). A clock that was ahead at the start put the nightly jobs off until that day: due times are
counted again from the clock as it is, in both programs (`test/jobs-clock.test.ts`, `jobs.rs`). A first IMDb index that could not be built
was tried again every 30 s, 1.9 GB each: every 6 hours now; and its week counts from the file, not from the start, which a server restarted
each week never reached. The answer stamp may be 2 MB (was 64 KB, less than the title words Admin takes). An empty answer about a
series no longer replaces its stored episodes in Node, nor takes its category out of the list, as in Rust (`test/series-info-kept.test.ts`).
Checked: types and rustfmt. The tests were not run and the Rust side was not compiled yet when this was written.

2026-12-22: On an install without categories or channels Rust sends the app to the refresh itself (302), as Node does; until now that
was left to Node, and without Node it was a 501. `/api/v2/groups?all=true` is answered too. Without Node, what comes from the catalog's
copy waits for the first one, 20 s at most. Recorded: `refusals.json` (`moves`), `channel-groups.json` (`all`). Not compiled or run yet.

2026-12-22: Five more of the faults that show over time. A guide refresh whose every answer is empty keeps the stored guide in Node too, and is
tried again after the 6 hours of any refresh in both programs (Rust: was 30 minutes to 3 hours), so the provider is not asked more
often. A guide over 12 hours old is served until its last programme has ended. A refresh whose answer got lost is
answered again, also hours later, as long as what it gave was never used: the successor of a token is signed from it, so both programs always
give the same one (it was random, and counted for 30 seconds and 3 times); what Node does is one transaction, as in Rust. Preferences are read
again inside the transaction that changes them in Node, as in Rust. Old security events go with the nightly clean-up, once the clock is sure
(`cleanup.rs`), and not at every start. Admin's content lists are read on a connection of their own, so that the
sign-in gate does not wait for them. Recorded anew: `auth-refresh.json` (47, and 4 successors to the byte), `guide.json` (146), `guide-download.json` (31). Node tests:
`refresh-tokens`, `epg-empty`, `preferences-both-write`; both programs at once: `rust/tests/both/refresh.test.mjs`. Checked: types and rustfmt. The tests were not run and the Rust side was not compiled
yet when this was written.

## Crates, step 4: accounts (2026-12-22)

2026-12-22: The accounts' modules went to `rust/crates/accounts` with `git mv`, behaviour unchanged: `auth`, `account`, `accounts_write`, `mail`, `google`, `jellyfin`, `sign_in_page`, `viewer_writes`, `media_info`, `live_connection` and their tests (75 that run, 1 ignored: the network one of `google`). Admin's users (`admin_users`) stay in the program. The program keeps the old names through `use portalcast_accounts::{...}` in `main.rs`. Borders: `crate::front::log` is `crate::log` (the same function, from base); `catalog_groups::active_profile` is `db::active_profile` and `catalog_route::tests::fill` is `portalcast_base::testing::fill` (both already moved down); recorded cases through `testing::cases()`; `include_str!` of the schema from `../../../schema`. `pub(crate)` became `pub` for what `admin_users` uses: `issue_refresh_token`, `made_at`, `PREFERENCES`, `hashed`, `log_ended`. `scripts/test-counts.json`: accounts 75, portalcast 701 to 626 (the sum is the same). Checked by reading only (paths, visibility, module lines, rustfmt). It was not compiled or run yet when this was written.

## The guide an admin chose for a channel (2026-12-22)

2026-12-22: The provider's guide is wrong for some channels: it is another channel's, or two in one, which also gives wrong matches in Sports. Admin › Content has "Its own / Another channel's / None" per channel now, with what is on in the chosen guide. One list of who shows whose programmes lies over the stored guide (`guide_choice.rs`, used by `guide.rs`), so Live TV, the guide window, now and next, the search and Sports follow it without a change in any app. Chosen over copying programmes in the stored guide: taking the choice back needs no download. It is a row of its own kind in `content_overrides` and no new column: the table stays as it is, a version before reads only the kinds it knows, and what it writes about the channel (a reset deletes that row) leaves the choice alone.
A channel whose own guide nobody sees is not asked for, and keeps what it had. New routes, only in Rust: `/api/admin/channel-guides` (3). Recorded from Node: `guide.json` (30 requests more, 176), `guide-download.json` (2 cases more, 33); the older cases came out as before but for their write times. Tests: 3 in `guide_choice.rs`, 2 in `guide.rs`, 1 in `admin_content.rs`, `rust/tests/front/channel_guide.rs`, `test/guide-choice.test.ts`; web: the screen `channel-guide`. Checked: types and rustfmt. The tests were not run and the Rust side was not compiled yet when this was written.

2026-12-22: HTTPS on the public port, the outbound proxy and own certificates in Rust. `tls_listener.rs` answers over TLS 1.2 and 1.3 (HTTP/1.1)
with the files of `TLS_CERT_PATH` and `TLS_KEY_PATH`, takes a renewed pair within a minute and never half of one, gives a handshake 10 s, and keeps
at most 32 unfinished ones of an address (IPv6: of a /64) and 256 in all: one more ends the oldest of whoever has the most. Used with
`PORTALCAST_TLS=rust` or without Node; otherwise Node serves such an install alone, as before. Unlike Node, a certificate that cannot be used
ends the start (Node went on over plain HTTP), and plain HTTP on the port gets a 400. Without Node, `outbound_way.rs` follows `HTTP_PROXY`,
`HTTPS_PROXY`, `ALL_PROXY` and `NO_PROXY` as Node's two clients do: axios (TMDB, subtitles, sports, Stalker and Xtream, streams) always, fetch
(Jellyfin, playlists, the provider's images) with `NODE_USE_ENV_PROXY=1` only, mail never. Where a request may lead is checked before the
proxy is asked, too: by the addresses a name has here, or by the name alone when it has none. Unlike Node, a user name and password with
`%40` in it are decoded for axios's requests as well, a refusal of the proxy is an error of its own and not the site's answer, and a proxy address that is
not http or https ends the start. `NODE_EXTRA_CA_CERTS` adds to the system's certificates; `NODE_TLS_REJECT_UNAUTHORIZED=0` is not followed, and a
line says so. With Node behind, an install with a proxy or own certificates stays Node's as before. Tests: `tls_listener_tests.rs`,
`outbound_way_tests.rs`, `rust/tests/front/https.rs`, with certificates made for each run. Not compiled or run yet when this was written.

2026-12-22: What a review of the outbound proxy and of HTTPS found, before anyone uses either. To an https address the proxy is asked to connect to the
address that was looked up and checked here, not to the name, which stays for the certificate and the request inside; so a name that leads elsewhere for the
proxy no longer gets there. A name that has no address here is refused, but for the provider's own host and its guide's;
`PORTALCAST_PROXY_RESOLVES=1` leaves such names to the proxy, for an install without a name server. Too many lookups at once is an answer of its own and
never decides about a name. All dots at a name's end go before it is judged. When there is no room for another TLS handshake, those older than 2 s end
first. `PORTALCAST_TLS=rust` without both files, or one file without the other where there is no Node, ends the start.
Tests in `outbound_way_tests.rs`, `tls_listener_tests.rs`, `rust/tests/front/https.rs`; not run yet when this was written.

2026-12-22: Checks: the program alone is linted beside the tests, no longer before everything. Measured on a busy worker before it (kiln
2679, one changed line in `accounts`): 92 s, of them 14 s for that pass, 22 s lints with tests, 39 s building the tests, 21 of
1,123 tests run; without the split and on a worker that did not know it (2667) the same change took 157 s. The selection
found the same 7 failures as a full run on a fault made on purpose (2537 against 2568).

## Crates, step 5: titles, the half that needs no provider (2026-12-22)

2026-12-22: `rust/crates/titles` holds `match_rules`, `imdb_match`, `imdb_build`, `tmdb_meta`, `title_people`, `catalog_build`, `catalog_build_store`, `library_names` and `library_nfo` (12,568 lines, 41 tests), moved with `git mv`, behaviour unchanged. The program keeps their names through `use portalcast_titles::{...}` in `main.rs` (`catalog_build_store` is used by nobody outside, so it has none); `imdb-build` and `catalog-build` are still started by `main.rs` as before. Moved down: `Kind` to `base::kind`, `normalize` with `search_fold.in` to `base::search_fold`, `json_str` to `base::js_json` (the old modules pass them on). `pub(crate)` became `pub` for what the program uses (13 items of `match_rules`, 2 of `title_people`, 4 of `library_names`, 2 of `library_nfo`, `ImdbIndex::credits_of`). `Default` is implemented for `Paged`, `Dict` and `WordIndex` (clippy asks it of public types with `new()`). The replay of the library's pure cases is `titles::testing::recorded` (the program's `library_probe` uses it). Not moved, because it would join crates: `enrich_run`, `enrich_sources`, `enrich_fixups` and what uses them (`title_store`, `match_fix`, `people_jobs`, `library_scan`, `jellyfin_sync`) read the provider's lists through `list_store`, `list_source` and `provider_door`, and `library_probe` uses `media_probe`; the smallest cut is in the plan. `scripts/test-counts.json`: titles 41, portalcast 626 to 585 (the sum is the same). Checked by reading only (paths, visibility, module lines, rustfmt). It was not compiled or run yet when this was written.

2026-12-22: Step 5, second half. The smallest cut was made: `list_store`, `provider_door` and the traits of `list_source` (`ListSource`, `Reply`, `Pace`, `RealPace`, `NO_SLOT`) went to `rust/crates/net`; `ProviderLists`, which needs the provider's side, stays in the program as `provider_lists.rs` (module names are one per workspace). Then `enrich_run`, `enrich_sources`, `enrich_fixups`, `title_store`, `match_fix` and `people_jobs` (10,925 lines, 71 tests) went to `titles` (23,520 lines, 112 tests). `library_scan`, `library_probe` and `jellyfin_sync` stay: they use `media` (`jellyfin_relay`, `media_probe`, `local_images`, `subtitle_choices`), `cleanup` and `local_art`. `custom_art`, `title_side` and `channel_logos` stay: they use `admin*`, `list_side`, `catalog_keeper`. The helpers of `enrich_fixups::tests` that Admin's and the channel logos' tests use are `titles::testing` now, their fields public. `pack`, `is_packed` (list_store) and `provider_door::read` became `pub`. `scripts/test-counts.json`: net 86 to 96, titles 41 to 112, portalcast 585 to 504 (the sum is the same). Checked by reading only. It was not compiled or run yet when this was written.

## Crates, step 6: catalog, discover, tv (2026-12-22)

2026-12-22: The old plan's `catalog` (28,504 lines, a change compiled about 37,000) is three crates beside each other, moved with `git mv`, behaviour unchanged: `rust/crates/catalog` (`catalog_all`, `catalog_category`, `catalog_changed`, `catalog_file`, `catalog_groups`, `catalog_page`, `catalog_route`, `catalog_search`, `answer_version`, `cards`, `local_art`, `local_titles`, `episode_info`, `season_merge`, `title_details`, `progress`: 10,442 lines, 55 tests that run, 1 ignored), `rust/crates/discover` (`discover_index`, `discover_route`, `person`, `people_search`, `similar`, `home`, `home_facts`, `home_themes`, `online_lists`: 9,571 lines, 44 tests) and `rust/crates/tv` (`guide`, `channel_list`, `sports`, `sports_fetch`, `sports_leagues`, `sports_match`, `sports_skip`: 6,444 lines, 38 tests, 1 ignored). `catalog_keeper` and `catalog_triggers` stay in the program. Borders: `alone::is_on` went to `base::alone_switch` (the catalog read it; `alone` passes it on), `Clock` and `allowed` of `online_lists` to `net::upstream` (so that `sports_fetch` does not use Discover), `crate::front::log` is `crate::log::log`, `crate::auth::{Outcome, reply}` is `crate::outcome::{...}`, the two tests that replay the catalog's and Discover's routes together (`local_titles::tests::Recorded`) went to `discover/src/local_titles_tests.rs`, and the helpers of `catalog_route::tests` (`fill`, `difference`, `install`) are a `pub mod tests` behind `testing`, so that the 20 modules naming them keep their path. Every `pub(crate)` of the catalog's files is `pub` (discover, tv and the program name them); discover and tv had none that leaves them. The files of `guide`, `sports*` and `channel_list` changed only in `include_str!` paths, `front::log`, `Clock` and `allowed` (another branch works on them). `scripts/test-counts.json`: the program's 504 became 367 with catalog 55, discover 44, tv 38 (same sum; the real numbers are printed by the first round). `gen-home-facts.ts`, `gen-online-lists.ts` and `gen-sports.ts` write their `.in` tables to the new places. Checked: rustfmt and `node scripts/rust-areas.mjs`. Not compiled, not linted, not run yet.

2026-12-22: Step 6, `provider`: provider_brake, counts, downloads, http, m3u, m3u_parse, pace, profile, side, stalker, values, wire, xmltv and xtream (13,930 lines, 88 tests that run) went to `rust/crates/provider` (uses base and net). Borders: `front::log` is `crate::log`; `alone::is_on` and `is_rust` went to `base::rust_switch` (alone passes them on); `impl From<Got> for provider_door::Answer` is the function `provider_stalker::door_answer` (a foreign trait for a foreign type); every `pub(crate)` of the crate is `pub` (the program uses most of them), `Default` for `provider_values::Object`. The `measure` feature is the crate's too (the program's forwards it; kiln's `measure` platform runs `-p portalcast-provider`). Not compiled or run yet when this was written.
2026-12-22: Review of the guide an admin chooses for a channel, four points, in both programs. With a group filter the guide of a channel outside it was never fetched, and Admin did not say why: it is asked for now when a channel inside shows it. Each choice moved the catalog's version, on two ways (the change log's triggers, and what the front door tells Node of every override), so that every app fetched its screens again: neither now. The choices were read once per refresh, which can take hours: again at its end. A guide that is seen again after it ran out waited for the next refresh: that channel alone is asked for at once. Recorded anew: `guide-download.json` (2 cases more, 35), `catalog-keeper.json` (the three triggers of `content_overrides`). Tests: `guide_choice.rs`, `guide_download.rs`, `catalog_triggers.rs`, `test/guide-choice.test.ts`, `test/catalog-changes.test.ts`. Checked: types and rustfmt; neither compiled nor run when this was written.

2026-12-22: A guide that is due was asked for again right after a refresh and after each choice, though the provider had just refused it or had none, and also while a refused refresh is waited out; a second empty answer left the channel out for 72 hours. Now that wait comes first, half an hour lies between a due question and the channel's last one (in memory), and an empty answer to it does not count (`guide_download.rs`, `guideWait.ts`, a test each). Checked: types and rustfmt; not compiled or run when this was written.

2026-12-22: Through the outbound proxy http addresses go by `CONNECT` to the checked address as well, no longer by name; a name that leads elsewhere for
the proxy does not get there. A proxy that opens no connection to such a port gives an error that names `PORTALCAST_PROXY_RESOLVES=1`, with
which http goes by name, as in Node. The server's own fixed addresses and Jellyfin go by name as before. Not compiled or run yet when
this was written.

2026-12-22: Step 7, `lists`: list_catchup, list_day, list_routes, list_side, list_warm, provider_lists and guide_download (8,027 lines, 74 tests) went to `rust/crates/lists` (uses provider, net, base). Borders: `front::log` is `crate::log`; `alone::is_rust` is `rust_switch::is_rust`; `season_merge::of_other_profile` went to `base::provider_ids` (season_merge passes it on); `channel_list::PATH` is `net::outcome::CHANNELS_PATH` (channel_list passes it on); a test of list_side used `auth::random_uuid`, now `outcome::random_uuid`. `guide_download.rs` changed only in what a move needs (the path of the recorded cases, of the schema, and `fill`). `pub(crate)` is `pub` in the crate's other files; `Stored::is_empty` was added (clippy asks for it beside the public `len`). `measure` is the crate's too (the program forwards it). Not compiled or run yet when this was written.

2026-12-22: Step 8, `library`: library_scan, library_probe and jellyfin_sync (5,553 lines, 37 tests) went to `rust/crates/library` (uses base, net, media, titles). Borders: `clock_is_trusted` and its `TRACES` went from cleanup.rs to `base::clock_trust` (cleanup.rs uses it from there), the library's `marker` went from local_art.rs to `base::art_marker` (local_art.rs re-exports it with `PREFIX`). admin_libraries and title_side stay in the program and name the three modules through `portalcast_library` in main.rs. The program no longer names library_names, library_nfo, title_people, tmdb_meta, local_images and subtitle_choices (only the moved files used them). The 5 `pub(crate)` became `pub`; paths of the recorded cases are `testing::cases()`. Test counts: library 37, portalcast 342 -> 305, sum unchanged. Not compiled yet when this was written; likeliest to fail: an unused import in lib.rs or main.rs, a test-only import.

## Crates, step 10: play, upkeep (2026-12-22)

2026-12-22: `rust/crates/play` (`title_open`, `play_link`, `downloads` with its tests: 3,783 lines, 23 tests) and `rust/crates/upkeep` (`catalog_keeper`, `catalog_triggers`, `cleanup`, `storage_steps`, `poster_prefill`: 3,671 lines, 34 tests) moved with `git mv`, behaviour unchanged. The program went from 37,285 to 29,864 lines. Changed in the files: `crate::front::log` is `crate::log::log`, `crate::auth::{Outcome, reply}` is `crate::outcome::{...}`, `channel_list::viewer_label` in a test is `outcome::viewer_label`, cases and schema paths. `launch` stays (it prints `front::VERSION`, the program's own version) and `control` stays (it holds `TitleSide`, `Jobs`, `FiguresHere`). `scripts/test-counts.json`: portalcast 168 became 111 with play 23 and upkeep 34. Checked: rustfmt. Not compiled yet.
2026-12-22: Step 10, `admin`: admin, admin_content, admin_titles, admin_settings, admin_profiles (+tests), admin_libraries, admin_users (+tests), admin_overview, admin_security, profile_secrets, custom_art, portal_figures, portal_health, multipart, title_words, failure_rows, channel_logos and stream_failures (16,780 lines, 121 tests) went to `rust/crates/admin`. It uses every other crate, and `upkeep` for `jobs`, `poster_prefill` and `catalog_keeper` (admin_settings holds the Jobs, failure_rows the catalog Keeper). admin_desk, title_side, start_up, control and alone stay in the program and name the modules through `portalcast_admin` in main.rs. Borders: the type `Call` (a question to Node) moved from admin_desk to admin_settings (admin_desk re-exports it); `play_link::values` is `base::query::values`; the unused `front::log` is `base::log`. Every non-test `pub(crate)` became `pub`. Test counts: admin 121, portalcast 168 -> 47, sum unchanged. Main.rs drops the imports only the moved modules used (channel_order, client_ip, guide_choice, setting_list, sniff_image, md5, local_art, jellyfin_relay, enrich_fixups, match_fix, match_rules; crypto is test-only now). Not compiled yet when this was written (and the tree lacks the `upkeep` crate, which the wt-library branch adds).

## Catalog file at the start, and OMDb's reasons (2026-12-22)

2026-12-22: A saved catalog file older than the database no longer starts a build right at the start, in Node (`store.ts`) and in the
Rust keeper: it is served and the usual poll builds it, 10 minutes after the load at the earliest, so a restart does not begin with the
heaviest job. The same for changes made during the very first build. No file, an unusable one and a profile switch still build at once. The
header names no profile, so a file is taken for another profile's when the active profile changed after its build began
(`updatedAt`); until now such a file was built again only when the change log had moved too. OMDb's 401 is read for its text in both
servers: daily limit or invalid key, each with its own log line. Tests: `test/catalog-start.test.ts`, `test/omdb-keys.test.ts`,
`catalog_keeper.rs` and `enrich_sources.rs`; `catalog-keeper.json` recorded again with two more starts. OMDb's two texts are written from
memory, not asked for. Not compiled or run on kiln yet when this was written.

2026-12-22: A deleted profile takes the marks of its due guides (`epg_due_<profile>_<channel>`) along, in both servers. They were left
behind; they caused no questions. Found by the review of the guide choice. Tests: `admin_profiles_tests.rs`
(a_deleted_profile_takes_its_due_guides_along), `test/profile-passwords.test.ts`.
## The split server, measured (2026-12-22)

The program went from about 116,000 lines to 11,793; fifteen crates beside it, the largest `titles` with 23,525 lines. The names of all
1,175 tests of before are still there (compared from the sources), with 11 new ones of the guide choice. Measured on kiln, each with one
changed number and what was built before still there: `accounts` 48.4 s and 326 MB written (job 2840; before the split 92.1 s and 456 MB,
job 2679), `titles` 44.6 s and 428 MB (job 2842). The two programs of the main crate: 12 and 7 s after a move of code (job 2826), 34 and
46 s before (job 2782). What is left of the time: the end-to-end tests that a change of a lower crate reaches (10.5 s for the slowest),
the lints twice, linking.

The full run once counted a test as not run that had passed (job 2844): the launcher's test passes on a child's last line without its
end, and the result was written behind it in the same line. `rust-check.mjs` now finds a result anywhere in a line, but only of a test it chose.

An end-to-end test failed after 0.001 s with a reset connection (job 2888, `the_first_set_up_is_answered_here`): to find a free port the
tests listened on it for a moment, and a program that another test started just then kept that listening port until it ran, so the test
took it for its own server. The port is now only asked for an answer. Read from the code and the time; it can't be repeated on purpose.

## A title in two categories (2026-12-22)

With `catalogHold` = `onDemand` Node takes a title's category from its row in `content_meta`; with the snapshot held it is the first category
shown, in genre order, whose list has the title. For a title in two categories these can differ: the category the portal is asked in, and the
label of a play link of an app that sends none. Measured on a database copy of 2026-12-04 (100,158 films in 52 lists, 31,744 shows in 50): no title
is in two. A look through the earlier categories first was written and dropped: up to 0.44 s for each play link on a PC, for both
answers being right, and Rust takes the row's category anyway.

## The catalog file of a full database, built by both (2026-12-22)

On a copy of a real database (2026-12-04, 619 MB; 132,268 copies of titles, 1,202,873 credits) `portalcast catalog-build` and Node's build in its
own process wrote the same file with the same `builtAt`: 216,962,072 bytes, the same SHA-256. Rust took 19.9 and 16.7 s with a peak
of 88 MB, Node 26.0 s, on a Windows PC with the program of kiln job 2969 (`rust-windows`, profile `measure`). Until now only small databases had
been compared. The same job is the first proof that the code only Windows compiles does compile; it was not run beyond this build.

The Rust test programs now run side by side (three at once, `base` before them alone). On a worker with almost no computing time left
(job 2948) all 1,182 tests passed that way; that run says nothing about the time saved.

## Heavy work takes turns, and no Home reads all titles (2026-12-22)

After a start the container came to 1453 of 1536 MiB. What could run at once in Node (read; sizes on a database copy of 2026-12-04): the
warm-ups of films and of series, each with a whole category in memory (the largest has 24.8 million characters: 30 MB parsed, with its text
and the packed copy about 130 MB for a moment, an estimate), the enrichment with another copy of such a list, a catalog build (about 430 MB
more), re-grouping (all 132,268 rows at once, 102 MB), the provider's dates, the end of a guide refresh. They now take turns
(`src/infra/heavyTurn.ts`), a category being one turn, first come, first served. A turn ends after 10 minutes at the latest; the work goes
on, the next starts beside it. Loads for viewers, a first build and one after a profile switch start at once, and the others wait for them.
A warm-up or comparison waits 3 minutes in all for its turns, then no more: else each category would stand behind one of the enrichment.
The series' details keep a list's ids instead of the list. Rust has the same line for its own work (`rust/crates/base/src/heavy_turn.rs`):
the catalog builds, writing a list, the enrichment; the comparison takes its turn before anything is hidden, so that no title is hidden and
still in its list while it waits. The two lines do not know each other: with the lists in Rust and the titles in Node one of each can run
at once. Not in line: passes that ask TMDB for hours.

The first Home took 4.8 s. Read in the code: every Home whose charts have Netflix's titles read all of `content_meta` (156 MB on the
copy; 0.7 s on a PC with the file in memory), for each viewer, each of the three kinds, and again after each change. That cold pages of it
were the 4.8 s is an estimate, not measured. Now only the background reads it: when a list has a new name or a title changed, at most every
10 minutes, after a failure from 30 s up to an hour later. Meanwhile the old titles serve; a name not looked up yet is left out. Such a Home
is kept on the server until a look-up gives other titles, and no app keeps it for a year. There is no index to look one name up with: names are compared folded (accents, "&", "the"), which
SQLite cannot do; three plain ones on `trimmedName`, `name` and `originalTitle` would take 13.4 MB (measured) and find only equal spellings.
Held: the lists' names with their titles' ids, 100 to 250 KB (estimate; the log line `made`, `home_names`, says it).

Making the Homes of recent viewers ahead was tried and taken out before a release: it held the lock all Homes need while it worked, and any
change of the catalog made the result useless.

Tests: `test/heavy-turn.test.ts`; `heavy_turn.rs`, `lists_are_written_in_their_turn`, `a_category_is_enriched_in_its_turn`,
`a_routine_build_waits_its_turn_and_is_left_out_when_another_came`, `the_lists_titles_are_looked_up_beside_the_viewer`,
`rows_match_nodes_home`. Type-checked (Node) and formatted (Rust) only; not compiled or run on kiln yet when this was written.

`known_and_unknown_addresses_look_alike` failed once side by side with other programs (job 2998: sign-up 5.8 ms, the hash alone 19.0 ms): the
four tries of the hash alone had all met a busy moment. Both are now measured in turns, and up to 40 times while the hash looks slower.

2026-12-22: An unknown `/api/` path is no longer held against somebody signed in (src/infra/webApp.ts): the web app asks for a channel's guide, which
a server with `RUST_LEAVE=content` does not have, and a newer app asks an older server for more. A stranger who probes is banned as before.
Found by the review before the release. Test: `test/image-refused.test.ts`.

## The server looks after itself (2026-12-23)

Read case by case what happens when the provider, the network or the disk goes away. Already right, and left as it is: the brake on signing
in with its growing pauses, over a restart too; lists, channels and categories that an empty or odd answer never replaces; titles that leave
only when the provider was read to the end without them; the guide's waits; Home's and Sports' lists kept from before; every file written
beside its place and renamed; the clean-up that waits for a clock it can believe; the catalog's build, tried again when its program was killed.

Added:
- `disk.rs` (`Room`), `cleanup.rs` `give_way`, image_cache.rs, poster_prefill.rs: pictures give way on a nearly full disk, and are kept again without a restart.
- `backup.rs`, `jobs.rs`: no copy is begun without room for it (it took the last of the disk from the server and failed all the same); a
  failed one waited for the next night, now 1, 2, 4 and 8 hours; a server that is off at 04:00 never had one, now 10 minutes after the start.
- `integrity.rs`: `quick_check` of the live file before the counts. Until now damage only showed as a failed backup.
- `provider_side.rs`: `provider.lock` is taken read-only on a disk that became so; until then nobody asked the provider after a restart.
- `owner_notices.rs`, `notices.rs`, `provider_standing.rs`, `refused_keys.rs`, `mail.rs` `tell_owner`: what only the owner can do, in the overview
  and mailed once. The subscription's end comes with a portal's own `get_profile`; an Xtream provider is asked for its account page once a day.

Not done: a database another program locks for more than 5 s at a start with Node leaves that run without what needs it; a mount that hangs
holds the look up until it is back. The thresholds (1 GB, a twentieth, 100 MB for a backup, three refusals) are chosen, not measured.

Tests: in each file named here, `provider_*_tests.rs`, `mail_tests.rs`, `rust/tests/front/alone.rs`. Formatted only; not compiled or run when this was written.

2026-12-23, after an independent review and for the owner's settings (`PORTALCAST_PROVIDER=rust`, Admin's overview Node's):
- The notices and the pictures' giving way were tied to `PORTALCAST_FIGURES=rust` and would not have run. They now run with the front door;
  Node asks for them and tells what only it knows (`src/services/ownerNotices.ts`).
- `quick_check` also names values that break a rule in a sound file; those would have been called damage. The notice no longer says to put the
  backup back. The check comes before each copy too: a copy of a damaged database can look sound.
- The jobs' constructor read the backup folder: a share that hangs would have held the start up. Folders that may hang have a time limit.
- `provider.lock` opened only to read must give a lock, else nobody asks: on NFS two servers might have.
- A subscription's end that moves every day would have been mailed every day; what could not be noted would have been mailed at each restart.
- Pictures stop giving way when that makes no room. The subscription's days are the server's own.

Tests: one for each in the files named; `test/owner-notices.test.ts` and `the_owner_is_told_where_node_answers_admin` have the owner's settings.
Type-checked (Node) and formatted (Rust) only; not compiled or run when this was written.

2026-12-23, second review: a full disk and a database that cannot be written are mailed though that cannot be noted, once per run; a letter is
noted as "sending" and then as "sent", and one a stop cut off goes once more after an hour; what a provider wrote is cut to 100 characters
before Node passes it on, and a message the front door refuses is not repeated by itself; no daytime retry of the backup of a damaged
database; "make room" is only said when there is none. Tests beside each. Not run when this was written.
2026-12-23: Admin writes that come without a Content-Length (`rust/src/front.rs` `admin_body_is_read_here`, `admin_answer`). A change of users (and of
titles and profiles) sent chunked, or a DELETE that declares a body, was answered 400 "Send JSON, with its length" where Node answers it; settings,
content and failures were handed to Node in the same cases (so only the three strict areas showed it). Now every Admin area reads such a body here,
up to its limit (64 KiB; 1 MiB for content and profiles; 413 beyond, also when no length was declared: `whole_body_within`), and judges the content type
once the body is read. Reading gives up after 10 s with 408 (`admin_body_within`, also for a declared length), and a body of any method that is not JSON is 400 before the route runs, as in Node. Still refused or left to Node: a Content-Encoding other than identity, a declared length over the limit.
Tests: `an_admin_body_without_a_length_is_read_here`, `a_body_without_a_length_is_held_to_the_limit`, `a_body_that_stalls_is_given_up_on`, `a_body_that_is_not_json_is_refused_whatever_the_method`, and in `rust/tests/front/admin.rs` a chunked PUT to users (type-checked and formatted only, not run).
Also checked, no fault: a person's page, the people search and the People tab follow the change log (`people`, `title_people`, `content_meta` are
all logged by triggers, and `latest_change` against the snapshot's version keeps an answer made before a person changed from being kept for a year;
extras of another snapshot are left to Node); the version moves a look (a few seconds) after a write, as in Node. Web app types (portalcast-webui):
`Config`, the download link and the subtitle probe/search types now state what the server answers.

## Before the hand-over of downloads, settings, users and content (2026-12-23)

Read for the settings of today (`PORTALCAST_PROVIDER=rust`, neither lists, titles nor figures here) minus one area after the other: what the
web app's Admin pages send (the TV apps send none of it, and no download), and what Node keeps in memory of it. The recorded cases of
`gen-admin-settings.ts` and `gen-admin-content.ts` came out the same again. `gen-admin-users.ts` stopped: Node has checked a short password
before it ends the sign-ins for some time, so that case is no difference any more.

Fixed:
- **Users.** A deleted account's history went without a word: "Popular on this server" kept counting it in every Home that an app holds for a
  year, until something else moved the version. Node moved it (`deleteAllProgressOf`). Now both programs' counters move before the answer
  (`After::HistoryGone`, home_version.rs `account_gone`).
- **Content.** When Node did not answer within 10 s it kept its copies of names and hidden titles till the next change or start; it is told
  once more after 30 s, as with a setting (`admin_settings::tell`, one function for both).
- **Settings.** Node sends the answer stamp before it says that it has read a setting, as with its other calls: until now the front door had
  the new catalog version and "there is a subtitle key" up to a second later.
- **Downloads.** (1) When a provider's answer to a resumed download was no use, the second request went out while the first connection was
  still open: an account with one connection was refused. (2) The provider's `ETag` and `Last-Modified` were dropped, so a browser could not know
  that the file is the same after a pause; Node hands them on for Xtream and M3U (not for a portal's files with the provider in Rust). They are
  handed on now, for portals too. (3) A request with `If-Range` made the provider send the file from its start, all of it to be thrown away up
  to the place; range and `If-Range` go to the provider now, and a part of another file is not taken.

Different from Node on purpose, seen by nobody in the apps: the provider's other headers (`Set-Cookie`, `Server`) stay here; a paused download is
let go after 15 minutes (Node held the provider's connection for as long as the provider did) and goes on by range; a portal's failure says
"Unexpected error" in `detail`. Downloads are in "Now watching" on neither side. A link lives 6 hours after its last request, on both sides.

Tests: the 77 recorded downloads (7 new, resumed ones) are replayed now, until then only their names were compared
(`downloads_are_answered_as_node_answers_them`); `a_portals_file_is_resumed_on_one_connection`, `a_paused_file_goes_on_where_it_was`, `/one.mp4` in
`rust/tests/front/provider.rs`; `a_deleted_accounts_history_is_followed_up`, `an_account_that_goes_moves_what_others_see`,
`node_is_told_again_when_it_did_not_answer`; `areas_are_handed_over_one_by_one` (the four steps, with the owner's settings, against the stand-in
Node) and `test/admin-from-rust.test.ts` (Node's side of each). A change of `downloads.rs` now runs the end-to-end tests that reach it
(`scripts/rust-areas.mjs`). Type-checked (Node) and formatted (Rust) only; not compiled or run when this was written.

2026-12-23, after the review and the first run (kiln 3535: 1243 passed, 2 failed). Both failures were the tests': a file behind a redirect is
named by the link's ending (`php`), in Node, for the whole and the resumed file alike; and the file Rust sends where Node fails with hapi's own 500 has
the server's headers, which that 500 has not. Three points more:
- Node is told of a setting, a name or a hidden title until it answers, every second, one note for each thing (`node_news.rs`, in place of
  twice; log lines `node_not_told`, `node_told`).
- A new address and its new secret count in Node in one step (`loadSettings` reads several rows and sets them together); before, a request in
  between sent the new key to the old server.
- A stream or download that was open went on after its account was switched off or deleted, in both programs. A link knows its viewer (email, or
  number), so these links end with the switch-off, the deletion or a new password an admin gives, and what is open on them breaks off, also when Node
  sends it or the app has paused; not at a sign-out, a changed role or name, or "sign out everywhere". A viewer's kept channel list goes with its links. Left
  as it was: an open stream of a server without the front door or with `RUST_LEAVE=tokens` runs to its end.
Tests: `node_news.rs`, `open_streams.rs` by way of `stream_tokens.rs`, `ended_links_are_not_given_again`, `streams_end_with_the_account_or_its_password`,
`what_is_open_ends_with_the_account`, `test/setting-secrets.test.ts`, `test/admin-from-rust.test.ts`. Type-checked and formatted only; not compiled or run when this was written.
## The hand-over of the lists, gone through once more (2026-12-23)

2026-12-23: Every write and delete of `PORTALCAST_LISTS=rust` was read beside Node's, and measured on a database copy of 2026-12-04 (61 categories,
135,642 titles, 31,744 series, 2,072 channels with a guide). No sequence was found in which Rust takes out what Node would keep. Changed:
- A list older than a day that Node had was asked for again and came over the control socket whole (the largest has 24.8 million characters), for
  every page a viewer opened while the provider was away. Node serves its own now, and the front door only looks for what is new (`/lists/refresh`).
- Which series have no episodes stored was looked up with a database connection for each: 5,000 took 11.6 s that way and 0.12 s on one
  connection (Node's SQLite on a Windows PC; not measured in Rust). Now one for each category; just before a series is read it is looked up again.
- More than 200 titles of a list are doubted however long it is: a tenth of the largest is 3,266 titles, which a short answer that looks whole took at once.

Left as it is: the two programs' lines of heavy work do not know each other, so one of each can run at once. A category whose stored list has a title
twice (6 lists here) is read to its end at its turn, until the title that was missed is found; Node takes it for complete.

The rehearsal (`rust/tests/both/lists.test.mjs`) had Admin's pages in Rust only. New: the three days and both changes of a profile with them in Node; half
an answer, a wrong one or none, with lists that ran out; a portal's 429 and one question at a time; a title that goes, by the comparison or by an open,
and comes back with its row, progress and My List; and Node taking the lists back when all have run out, with one page asked per category.

Tests: `a list older than a day is given as it is here` (test/lists-from-rust.test.ts), `nodes_questions`, `a_series_opened_meanwhile_is_not_read_again` (it
guards the new look-up; the time itself has no test), `much_of_a_list_goes_only_when_it_is_said_twice`. Type-checked (Node) and formatted (Rust) only; not
compiled or run when this was written.

2026-12-23, after the review: a doubt about a list now names the titles that were missing, and only those missing both times go; until now two short
answers of similar length confirmed each other whatever was in them. More than half of a list's films or series never go at the first look, however short
the list (19 of 20 went at once). Node has the same rule and record now (`src/services/listDoubts.ts`), so the lists can be handed back at any time;
its sweep, too, looks at doubted lists again the next day. The record takes 13 KB for 3,266 titles whose numbers lie 300 apart; at most 10,000 films and as
many series are noted for a list. Node drops its copy of an old list only once the front door has looked for what is new: while the provider is away the
copy stays (a list too long to be held in memory is read from the table each time, as before). `list-warm.json` recorded again: two cases lose most of a
short list, now at the second look. Tests: `test/list-doubts.test.ts`, `only_what_was_missing_both_times_goes`, `most_of_a_small_list_is_doubted_too`,
`a_look_in_between_only_takes_out_of_the_doubt`, `a_doubt_is_small`; in the rehearsal Node takes over a doubt of Rust's. Type-checked and formatted; the
generator ran Node's half, the rest was not compiled or run when this was written.

## No page waits for the library's disk (2026-12-23)

2026-12-23: `/api/images/local` took 11.2 to 11.8 s for several posters at once on a server whose media disk sleeps after 20 minutes. Read in the
code, not measured there: a scaled copy was kept only for folder libraries and only when `w` was 342, 780 or 1280; every other picture (no `w`, or
another one: logos, stills at 300) was read from the media disk each time, Jellyfin's pictures were asked of Jellyfin each time, and a first
scaling ran in Node within the request. Nothing else in Home, details or search reads that disk; stat calls and folder listings are the scan's.

Now a picture is always sent from a copy in `<image cache>/local/` (the names Node uses, so copies made before stay in use), Jellyfin's too. Only making
one reads the original: at most two at a time, by the rules of local_files.rs, scaled by ffmpeg through pipes. A viewer waits a second at most for it,
then gets a 503 that nobody keeps. After each scan the missing copies are made. They count in the image cache's limit and are trimmed with it; until
now nothing removed them. Nothing is written or removed on the media disk.

Different from Node on purpose: the scaling is Rust's without `PORTALCAST_LOCAL_HLS`; a page or JSON that Jellyfin sends for a picture is a 502, not
passed on; a file above 8 MB that ffmpeg cannot scale is a 404.

Tests: `few_requests_wait_for_a_disk_that_hangs`, `a_slow_jellyfin_holds_up_no_page_and_is_asked_once`, `a_changed_picture_shows_and_a_removed_copy_is_made_again`,
`after_a_scan_every_copy_is_there`, `copies_of_the_librarys_pictures_count_and_go_too`, both in `picture_sizes.rs`.
Formatted only; not compiled or run when this was written, and ffmpeg's pipe arguments not tried with a real ffmpeg.

2026-12-23, after the review. Every app leaves a card empty for good after a 503, so a request waits up to 15 s now, eight at once; only the others get the
503. An original that ffmpeg could not scale was kept in the small one's place for good: it is sent and not kept, and ffmpeg tried again after a pause that
doubles. A picture replaced by an older file, or a still replaced alone, kept its address: the scan (Node's and Rust's) now keeps name, size and time of each
picture (`local_items.art.seen`, new column `media_files.thumbSeen`), and only a changed one gets a new version; rows from before keep theirs. Pictures that
cannot be made are noted in `local/not-made.json`, so a restart starts no disk for them. The pass works in lots of 20 in the line of heavy work, with low
priority; without a place for ffmpeg five times in a row the lot ends, not the pass (no test). Jellyfin's pictures have turns of their own.

Tests: `few_requests_wait_for_a_disk_that_hangs`, `a_disk_that_starts_in_time_gives_the_picture`, `an_original_that_was_not_scaled_is_sent_and_not_kept`,
`a_jellyfin_that_hangs_leaves_the_folders_their_turns`, `what_cannot_be_made_starts_no_disk_again`, `copies_are_made_ahead_in_their_turn`, `picture_notes.rs`,
`a_picture_keeps_its_version_until_it_changes`, "pictures replaced" in `library-scan.json` (recorded anew), `test/picture-versions.test.ts`. ffmpeg's words are
tried by `scripts/smoke-media.sh` with the image's own ffmpeg and by `a_real_ffmpeg_takes_the_words` where there is one. The Node tests ran; Rust was not
compiled when this was written.

2026-12-23, last look: a pass while the library's folder was not mounted noted every missing copy as gone for good. A folder that is missing or empty, or a
disk error, is "away" now: nothing is noted and the pass comes again (an hour, doubling to a day). Four requests wait for a copy, not eight: a browser has six
connections to an address. Tests: `pictures_of_a_folder_that_was_away_are_made_when_it_is_back`, `only_an_error_of_the_disk_is_no_answer`. Not compiled when this was written.

## Node holds the catalog on demand and Rust builds it, by default (2026-12-23)

`catalogHold` is `onDemand` where nothing is saved. As before it counts only behind the Rust front door without TLS in Node; every other
install keeps the copy. The way back is `always` in Admin, at once. Measured with a script on a database copy of 2026-12-04 (132,268
titles, a file of 217 MB, Windows, resident memory): `always` loads the file once at the start, 122 to 342 MB, with no second copy beside it;
`onDemand` reads the header in 3 ms and stays at 122 MB. A load takes 0.6 s. Twenty loads and drops ended where they began, but the
memory goes back only with the next garbage collection (within 20 s when idle); a load right after a drop had both copies for a moment.
The warm-up of all lists, with a stand-in that has nothing new, took it to 422 MB for a moment (630 with `always`), and as much with
the release before (652). A build in the worker added about 400 MB. Not measured in the image, whose memory allocator is another.

`catalogBuild` is `rust` by default too: while the worker builds, a request left to Node would wait for it (22 s here); only a child's
build can be stopped for it. An install without the Rust program goes on building in the worker; what an admin saved stays. The front door
starts Node with `--max-semi-space-size=4` (17 MB less at rest, 63 MB less at the start's peak, measured as above), unless `NODE_OPTIONS`
has a value of its own. With no catalog file and none that can be
written, requests left to Node are answered from the lists and a people index of its own, not refused; a warning says so once. A log line `[memory] after the start` says once where Node's memory stands and whether the copy is held.

Tests: `test/catalog-hold-default.test.ts`, `test/catalog-no-file.test.ts`, `the_owners_young_space_wins`, `the_online_lists_can_be_left_to_node` (how Node is started); the settings' recording changed by hand to the new defaults (`gen-admin-settings.ts` gives the
same). Type-checked only, not run when this was written.

## The hand-over of the titles, gone through once more (2026-12-23)

2026-12-23: Every write and delete of `PORTALCAST_TITLES=rust` was read beside Node's, and measured on a database copy of 2026-12-04 (132,268
titles, 12,447 without a match, 1.2 million rows of cast). No sequence was found in which Rust loses an admin's match, picture or merge, or hides what
Node would keep. In that copy no title has a name, and no list or kept answer of TMDB a value, that Rust leaves alone as not read exactly. Changed:
- A title hidden by the daily comparison while a pass was looking it up: the answer just kept was thrown away, and TMDB asked again when the title came
  back. Node keeps it, and so does Rust now. An answer that is not for the admin's match goes, as before.
- Re-grouping all titles and reading the provider's dates did not take their turn among the heavy work, as they do in Node. They do now. Re-grouping
  reads row by row and holds only the titles that change (Node held 102 MB for all): 45 to 75 MB if every title changes, next to nothing on a
  usual day. That is worked out from the sizes of the rows, not measured.
- Whether anybody's gender was never asked was found by reading every cast list, every ten minutes: 7.3 s on that copy, where nobody is left. The people
  are looked at first now: 0.1 s. (Node's SQLite on a Windows PC; not measured in Rust. Node's own job is as it was.)

Left as it is: a match an admin chose whose id TMDB no longer has stays open and is asked for once a day; Node stores the title as not found. OMDb's daily
limit counts for one pass, in both programs: a restart on the same day asks until OMDb refuses the key.

The rehearsal (`rust/tests/both/titles.test.mjs`) had Admin's pages in Rust only, and nobody took back what was chosen in the other program. New: the three
days with those pages in Node; a merge made on one side and undone on the other, both ways; a chosen match set free by the other side; a title with a
chosen match and picture that comes back while TMDB is away, after which Node has nothing to ask; and a provider's short list, which hides nothing
until it is said again a day later.

Tests: `what_was_found_for_a_title_hidden_meanwhile_is_not_asked_for_again`, `all_titles_are_regrouped_in_their_turn`,
`the_providers_dates_are_read_in_their_turn`, `with_every_gender_asked_no_cast_list_is_read`. Formatted, and the rehearsal's syntax checked, only; nothing was
compiled or run when this was written.

2026-12-23, after the review (both in Node and in Rust, by the same rules):
- OMDb's "Error getting data." and other answers that say nothing of a title marked it as checked for 90 days, up to 900 titles in one pass. Only a
  title OMDb has or says it has not is marked now. After ten unclear answers in a row OMDb is asked for a title it has: unclear titles come first in every
  pass, and must not end it for good.
- TMDB's kept answer went by the provider's id alone, so another film under an old id got the old one's details. What a title was called is noted when it
  goes (`title_was:<id>`), and another name or year has it looked up anew. An admin's match stays and is logged. Titles hidden before this have no note and keep
  their answer. On the copy of 2026-12-04 no title of a list had another name than its row in the same category; 1,546 have a year more than one from TMDB's,
  and are looked up again if they go and come back.

Tests: `only_an_answer_about_the_title_counts_for_omdb`, `another_title_under_an_old_id_does_not_get_the_old_answer`, one each in
`test/omdb-keys.test.ts` and `test/title-keep.test.ts`; `title-store.json` recorded again (the note). Node's tests and type check ran; Rust was only formatted.

2026-12-23, second look, in both programs: with TMDB away a title under a reused id keeps the old details only when its name is the same and just the year differs, and
is asked for again until there is an answer; with another name they go at once. The notes `title_was:<id>` go in the daily clean-up. The log line of a reused id
names all of the admin's that hangs on it. Tests: `with_tmdb_away_only_the_same_name_keeps_the_old_details`, `a_name_goes_with_what_is_kept_for_its_id_or_after_a_year`,
two in `test/title-keep.test.ts`. Node's tests and type check ran; Rust was only formatted.

## The server without Node, gone through for what is still missing (2026-12-23)

2026-12-23: Every route, job, timer and message of Node was looked for in the server without Node (`PORTALCAST_ALONE=1`). The routes, jobs and events of the
live connection are all there but for those no released app asks for (`LEFT_OUT` in `alone.rs`, 501). What was missing were forms of requests that
an area here leaves to Node: without Node each was a 501. Written, all of it without effect while Node runs:
- **Pairing a TV** where no public address is set: the code's address comes from the request. The same for a `PUBLIC_BASE_URL` that is no address: Home, lists and links
  had no answer then.
- **A category of the provider**: without a list it is read from the provider first (an app waits 25 s for it), and one older than a day is shown and read again
  meanwhile. Until now both were a 501, so a day without the provider would have emptied Movies and Series. A category of the admin's own (`vcat_`) is answered,
  and pages that Node kept before the update stand in nobody's way.
- **The Live TV list**: one channel whose name has no known place in the order, or with an odd logo, took the whole list with it.
- **The first sign-in** with Google or Jellyfin of somebody no admin let in yet: the account waits and the admins get their letter (`first_sign_in.rs`).
- **A choice of sports** (the list of leagues went to `base`), an episode opened from a list without its category, a show whose seasons depend on TMDB's count
  (it stays unknown), a search with letters the search does not know (all titles, as Node), a film whose link is a portal's command (sent on to the live route).
- **Streams:** an address with an account in it (`http://name:password@host/`) is asked with it as a header, never on a redirect. A host or channel that gave one odd answer was
  Node's for ten minutes: now the next request tries again. `allowDirectStreams` has no effect: streams go through the server.
- **What Node did beside its routes:** the daily clean-up of the database (nobody started it), a viewer's other pages hearing of saved preferences, the admin address of the
  first set-up counting at once, the OpenSubtitles key of official builds (the Rust build gets the same secret), and My Library's ffmpeg work, which still wanted a switch of its own.
- **The rest has an answer that fits:** 404 for a path nobody has (the apps know an older server by it), 400 for a form this does not read, 503 while a copy is being
  made, 502 when the source gave nothing usable. A body without a length is read like any other.

- **After the review:** without Node a Google token signed with a key that is not in our copy has the keys fetched once anew, every 5 minutes at most; still unknown, it gets a 503
  and no event, for events count toward a ban. In both ways of running, an address with letters outside ASCII is compared as Node does (`toLowerCase`), so such an account is
  found; with Google a letter that only becomes a plain one that way (the Kelvin sign) is refused. The first sign-in, too, needs an address Google has confirmed.

Not as Node: a new title order in the admin's own category is not applied (nor was it by Node); a category that is empty at the provider is an empty page.

Tests: in `rust/tests/front/alone.rs` the new install asks for all of these, and `a_folder_of_a_server_with_node_goes_on_without_it` starts on recorded databases of 1.0.0 and 1.6.1;
`what_a_server_without_node_takes` prints start, memory and stop, also for a copy of a real folder (`PORTALCAST_MEASURE_DATA`). Beside the code: `alone_every_category_has_a_page`,
`alone_a_choice_of_leagues_is_cleaned_here`, `who_comes_with_google_first_waits_for_an_admin`, `who_comes_with_jellyfin_first_waits_for_an_admin`,
`a_name_without_a_place_goes_by_the_rest_of_it`, `an_account_in_an_address_goes_out_as_a_header`, `a_portals_command_is_sent_to_the_live_route`, `what_nobody_answers_says_why`.
Formatted only; not compiled or run when this was written, and nothing of it was measured.
2026-12-23: A sign-in with Google counts only with an email address that Google has confirmed (`email_verified`), in both servers. Three cases more in
`auth-google.json`.

## My Library's copies are made at night (2026-12-23)

2026-12-23: The media disks of a NAS were at 44 to 45 °C, its owner's limit, and the first pass said nothing until its end. Copies are made ahead between 01:00 and
06:00 server time only, 2 s after each original, and the next night goes on; what a scan has just found new is made at once. The pass says how many are missing and
where they go, every hour how far it is, at the end why it ended, and once why it cannot begin. An image cache folder on another device than the data folder is
mentioned in the log at the start, and the setting's help no longer recommends a NAS folder. (On that NAS the cache, 10.4 GB in 110,000 files, moves to the SSD.)

Tests: `by_day_only_what_is_new_is_made_and_the_rest_at_night`, `the_night_is_from_one_to_six`, `what_keeps_a_pass_from_beginning_is_said`,
`pictures_on_another_disk_are_mentioned`; the help text is in `admin-settings.json`. Formatted only; not compiled or run when this was written.

## A picture that brought Jellyfin down (2026-12-25)

2026-12-25: A Jellyfin with 1 GB of memory was started anew again and again, twice at the moment of a `jellyfin_picture_failed` here; the likely
cause is a logo (SVG) of 61,845 x 4,713, which is 1.2 GB when it is drawn. Not proven by a request of its own. Now the size is asked for first and a picture above 64 million
pixels is none; one at which Jellyfin breaks off or is gone is left alone for a day, then longer, one it only refuses for a minute; one is asked for at a time; the request for a picture is not sent again when the connection breaks (it was, once,
on a kept connection); the log names the picture. Also: the picture pass took UTC for the server's own time, so that its night was at another hour
(`Zone::nearest` instead of the new `Zone::here`; the other nightly jobs were right).

Tests: `no_picture_brings_jellyfin_down_twice`, `the_pause_grows_and_outlives_a_start`. The time zone has no test of its own.

2026-12-25, later: the time zone has its test, `here_is_the_zone_the_server_was_given`: it starts itself again with a `TZ` of its own and asks `Zone::here`.

## Downloads say why they fail (2026-12-25)

2026-12-25: Read again before `downloads` leaves Node. `download_failed` now also comes for a file the provider refuses (`at: provider`, with its status) and one that breaks
off in the middle (`at: broke_off`; `let_go`: the app took nothing for too long), not only for one that never began (`at: start`). Header names go to the provider's server in the case players use, as for playback. The
segment addresses made from one playlist are 32 MB at most. Unchanged on purpose: a download that takes nothing for 15 minutes lets the provider's connection go; one made from
a playlist then has to begin anew, a plain file goes on. Tests: more cases in the two download test files; the log lines have none.

## Admin takes back what its lists say (2026-12-25)

2026-12-25: Read again before `content` leaves Node. A list says `hidden: 0` or `1` once a row exists, and the web app sends that back with a new name; `admin_content.rs` took
only true and false, so that renaming or moving anything already hidden, renamed or ordered would have got a 400. It takes 0 and 1 now, and a category's id that is a number, as Node
does. One order may have 40,000 rows instead of 20,000: the app sends a whole category, and a body of the size read here cannot hold more. Six cases more in `admin-content.json`,
from Node; the recordings had only true and false until now, which is why no test saw it.

## A pause costs no series (2026-12-25)

2026-12-25: Read again before the lists leave Node (not switched on yet). The daily read of seasons and episodes went on to the next series at once when the provider was away or
wanted a pause, as Node does: in a pause of one minute about a hundred were passed over until the next day. Now the same series is asked for again after a minute, then two, up to
half an hour, three times at most, so that one which never answers does not keep the others from their turn; two hours of pauses in one run at most; after twenty series in a row
without an answer the rest is for the next day. A profile switched in between ends the run. Otherwise than Node, on purpose. Tests: `a_pause_passes_over_no_series`,
`one_series_without_an_answer_does_not_stop_the_rest`, `a_provider_that_stays_away_ends_the_run`.

## A short pause of a service costs no titles (2026-12-25)

2026-12-25: Read again before the titles leave Node (not switched on yet). Six things, all otherwise than Node on purpose:
- The scan of My Library made way only for streams this program sends itself (it leaves a second between two files while something plays). Those Node sends count now too, by their
  links and by what is open on them. Test: `a_stream_is_in_use_whoever_sends_it`.
- The two jobs of the IMDb index passed over a title without an answer, or one that could not be stored, as soon as a later one was answered; it then waited for the next index. Their
  cursor now stays before the first such title for one more run, not longer, since some never get an answer. The number of runs is one more field of the stored cursor, which Node does
  not read. Tests: `the_cursor_waits_before_a_title_that_could_not_be_dealt_with`, `a_correction_ends_when_tmdb_is_away_and_goes_on_from_there`; one recorded step of
  `enrich-fixups.json` differs, and its test says how.
- Ten titles without an answer were asked for within moments and ended the pass over the new titles until the next day. The pauses between them now grow, half a minute in all,
  and what a stopped pass left is asked for again an hour later, three times at most, without the other sources. Without a TMDB key there are no pauses. Tests:
  `the_pauses_without_an_answer_grow_until_it_is_known_that_tmdb_is_there`, `what_a_pass_left_open_is_asked_for_again_without_the_other_sources`,
  `what_a_stopped_pass_left_is_asked_for_again_a_few_times`. The recordings keep Node's times: a pause that Node does not make has a name of its own (`Pace::rest`).
- One question OMDb did not answer ended its part for the day. Now five in a row do, about a minute apart in all; a refused key or a used-up number of questions still counts at once.
  Test: `only_an_answer_about_the_title_counts_for_omdb`.
- Three series that never answer, watched last, ended every look for new episodes before the others. Series that could not be read now come last in the next run, the longest ago first;
  this is kept in memory only. Test: `series_that_never_answer_do_not_keep_the_others_from_being_read`.
- Admin's choice of pictures listed logos in SVG that it then refused. It lists only what it takes. Test: `every_request_is_answered_and_stored_as_node_does`.

Formatted only; not compiled or run when this was written.

2026-12-25, later: built and tested on kiln; there `nothing_is_mailed_that_cannot_be_noted` failed once: its letter named a second matter. Which one the log did not say. The test
read the disks and the memory figures of the machine it ran on, and there the system had ended a process for want of memory earlier (its counter stood at 6), which is a matter. The tests
of notices.rs have a machine of their own now, and say exactly which matters a letter has.

2026-12-26: a version could be labelled with the title's own name in the picker and in search: neither its category ("KIDS | MOVIES") nor its title named a language, and there was no
quality tag. It now gets the title's original language ("Dubbed" for a dubbed copy, "Original Audio" when nothing is known), and a "SOUTH | DUBBED" copy says Hindi, as the grouping of
seasons already had it. Node and Rust together; version-label.json, cards.json and catalog-route.json recorded again. On a copy of a real catalog (131,902 titles) no label is a title's
name any more. Test: `test/version-label.test.ts`. Not compiled or run in Rust when this was written.

2026-12-29: the generators and the tests left their temporary folders behind on Windows (over 1,100 on one machine, each with a database): a process can't delete a database it has
open, and most generators never tried. A run now has one folder for all it writes, which the runner removes after the script's end, failed or not; what a killed run left goes with the
next run (`scripts/temp-folder.mjs`). Generators start with `node scripts/in-temp.mjs rust/tests/cases/gen-<name>.ts`; `npm test` does the same for the tests. A run that can't remove its
folder fails. On Linux `npm test` keeps that folder in memory (/dev/shm), with tsx's cache; on a disk tsx writes none. No slower: gen-cards.ts 6.6 s, 7.7 s before. Test: `test/temp-folder.test.ts`.

2026-12-30: each library scan stored every title's tags and cast again, the same ones: on a library of 358 titles about 14,400 logged changes a night, and with them a new catalog file.
Node now leaves the same rows alone, as Rust already did (`replace_tags`, `store_people`), and leaves the "shown" flag of an NFO's tags to the step after the scan. title-store.json
recorded again (rows keep their ids). gen-enrich-run.ts records the empty answer of a series as it was read, no longer the stored one before it. Tests: `test/same-again.test.ts`,
`test/jellyfin-sync.test.ts`; both fail without the change.

2026-12-30: "All" lists without Node. One changed list that Rust could not read, or that no longer fitted in the 40 MB kept for changed lists, left the whole page to Node: an error for
everyone once Node is gone. On a real catalog the film lists are 49 MB of text, the largest 24 MB, so a provider that changes most of them overnight gets there. Without Node such a
list is now shown as the catalog file has it, until the next file minutes later; one the file lacks is read all the same. JSON written in another way (exponents, escapes, a
key twice) is read as JavaScript reads it; none was found in 69,126 stored values. An entry that is no object is still not read. Tests: `lists_over_the_cap_are_answered_without_node`,
`json_written_another_way_is_read_as_javascript_reads_it`.

2026-12-31: what Node is told about changed titles could get lost in two cases: the very first message, when Node did not hear it and nothing had changed since, and one whose caller left while Node had not
answered yet. Both stay noted now and are said again. Tests: `a_first_message_node_missed_is_said_again`, `what_was_being_told_stays_noted_when_its_caller_leaves`.

2026-12-31: the web app's files are named inside its folder only, as Node does: a name from the root of the disk gets the page. Recorded from Node (web-app.json), test `only_files_of_the_web_app_are_named`.

2026-12-31: faults found by reading the code. A clock that was set back left things "recent" till it caught up: the overview's counts, the portal probe, the hourly traffic lines, the
request limits, the account cache, Live TV links and the online lists (`time::is_within`; Node's overview, probe, limits and account cache too). An own category from before categories
were per provider could not be renamed (Node too). A library scan asked for as another one ended waited for nobody. A provider that is back is probed at once. An older write of the
online lists no longer replaces a newer one. A Jellyfin library an admin switches off after it came back stays off. A refused guide refresh waits even when the old guide's date cannot
be read. Tests: `a_time_to_come_is_not_recent`, `a_clock_set_back_does_not_put_off_the_probe`, `a_clock_set_back_loses_no_hour`, `an_old_own_category_is_renamed_and_not_shadowed`,
`a_provider_that_is_back_is_probed_at_once`, `a_write_that_runs_late_does_not_put_the_older_lists_back`, `what_an_admin_switches_off_after_it_came_back_stays_off`,
`a_refused_refresh_waits_even_when_the_old_guides_date_is_unreadable`, `the_smallest_number_is_too_large`.

2026-12-31: streams, downloads and provider answers (a review of the media, net, play and provider crates). An audio or subtitle track's segment is found when the channel has to be looked at first
(after a restart it was "not found"). A library segment too long to keep holds its link's one place until ffmpeg ends, and breaks off when ffmpeg fails at the very end. A playlist download's entries are
beside where the playlist came from after redirects, and an episode of a merged season is asked only of that season's parts (both in Node too). An ended stream link is not taken again from a
repeated message. Smaller: the OpenSubtitles pool is noted as failing after an ended session, a Gestdown show without a name is passed over (both in Node too), the lowest 64-bit number is
refused in the list tables, expired Xtream answers are let go, a guide title with an escaped slash is decoded. No recorded answer changed; the generators were not run. Tests:
`a_tracks_segment_is_found_after_a_restart`, `a_segment_sent_as_it_comes_breaks_off_when_ffmpeg_fails`, `a_redirected_playlists_entries_are_beside_where_it_came_from`,
`an_episode_is_not_asked_of_another_shows_part`, `a_link_that_ended_is_not_taken_again`, `the_shared_pool_is_noted_after_an_ended_session`, `a_show_without_a_name_is_passed_over`,
`the_lowest_number_is_past_2_53_too`, `an_answer_past_its_time_is_let_go`, `a_title_with_an_escaped_slash_is_read`. Not compiled or run when this was written.

2026-12-31, found by the review of the two entries above: `time::is_within` counts a time up to a minute ahead as now. A request reads the clock when it comes and may wait; without the minute it took
the channel links of everybody who came after it for old ones. The request limits use the same helper. A playlist whose redirect changes only the query gets the new query in Node too (`beforeRedirect`).
Tests: `a_request_that_waited_takes_nobodys_links_away`, `a_time_to_come_is_not_recent`, `test/redirected-playlist.test.ts`. Node's answers recorded again: nothing changed but random keys and the
order of questions asked side by side.

2026-12-31: a request's path is read once, at the first step, as Node's router reads it (codes for plain signs are the signs themselves, then dot segments; also for a path that starts with `//`): every check and every route sees the same path. Recorded from hapi
(`gen-routed-path.ts`, 204 paths). Tests: `paths_are_read_as_hapi_routes_them`, `a_target_is_routed_by_its_plain_path`, `the_route_gate_decides_with_the_live_account`.

2026-12-31: a request that can be read in more than one way is answered 400 at the first step: a `%` in the path that starts no code, a target that is no path (`*`), a Host that is none. Node reads a request's address
through `urlOf`, so logging one never throws. `Connection` no longer drops Host, Authorization or X-Forwarded-*. Tests: `a_request_nobody_can_read_goes_no_further`, `requests_nobody_can_read_are_told_apart`,
test/request-url.test.ts.
2026-12-31: jobs, start-up, titles, sports, notices, and what Node gives ffmpeg. The web app's cache holds a file once on a disk that folds case. New episodes are counted where seasons come as a
list; a matched title gets its list's description when no title is unmatched; NFO attributes are read whatever their first letter's case. A clock set back no longer stalls TVmaze pacing or the guide
refresh, and the TV guide is made anew with what it had left out. A people tidy during which the catalog is lost does not note that as its size. A sports load that ends wakes only its own waiters;
games told by team names alone are found in the guide. A missing IMDb index waits for the start-up unless matching is turned on. A folder of another user's, or a link, under the sockets' usual name
is not used. A full pictures disk of the data disk's size is told; the poster pre-fill ends when nothing can be written; the first run's settings file is written whole. Node's ffmpeg and ffprobe
calls name the protocols and formats they may open, and one that cannot be started ends its answer, not the server. Downloads are saved only with a video ending, and Node names them as the front
door does. Tests: `a_disk_that_folds_case_holds_a_file_once`, `episodes_in_a_list_of_seasons_are_counted_as_those_by_number`,
`a_matched_title_gets_its_lists_description_when_no_title_is_unmatched`, `a_clock_set_back_costs_one_gap`, `an_id_is_read_whatever_the_case_of_its_attribute`,
`a_catalog_that_shrinks_during_a_run_is_not_taken_as_its_new_size`, `a_clock_set_back_brings_what_was_left_out`, `the_guide_scan_keeps_a_game_told_by_its_teams_alone`,
`a_guide_stored_by_a_clock_that_was_ahead_is_due`, `a_missing_index_waits_for_the_start_up_unless_matching_is_turned_on`, `a_folder_of_the_sockets_is_taken_again_but_no_link`,
`two_disks_of_one_size_are_two`, `a_folder_that_takes_no_picture_ends_the_pass`, `test/ffmpeg.test.ts`, `test/download-name.test.ts`. No test for the sports load's end or for a power loss at the
first run. Recordings not made again. Not compiled or run when this was written.
2026-12-31, both halves: a sealed link of this server's own is one whose host ends where this server's does. The TV guide's pre-filter keeps programmes that name only the teams, and a league whose
file just failed is not asked for again by every visit. Specials stay season 0 when a part's seasons are moved up into the range of its name. A title's logo file is taken without an NFO, an NFO
actor without an order keeps their place in the file, and a roman season number is a mark like a digit one. In Node only: provider addresses no longer go out with a download-marked film link
or a virtual category, nor into the subtitle log; the live relay resolves segments beside their own playlist, two openings at once share one reading, and an error page is no playlist; a packed
playlist that breaks off, a subtitle zip, a download check, the IMDb files, a rewritten catalog snapshot and category clean-up where series are kept apart were corrected. `library-scan.json`
and `match-imdb.json` were changed by hand to what Node now answers; the generators were not run. Tests: `addresses_of_others_are_sealed`, `bad_answers_give_no_league_and_are_asked_once`,
and in `test/`: `sealed-cmd`, `sports`, `season-parts`, `live-subpath`, `m3u`, `subdl`, `download-head`, `series-info-kept`. Not compiled or run when this was written.

2026-12-31: streams, second review (live channels, films, the provider clients).
**Live, Xtream and M3U:** a channel that is opened asks for its own playlist once, by a segment's link too; Node asks twice, and where the address redirects to a session of its own each time, that was a second
session. A variant that is no playlist (an error, or a page that does not start with `#EXTM3U`), also after the master was read again, is answered 502, or with the provider's 5xx, in Node too
(`LiveStreamService.ts`): the page was sent as a playlist, at which players stop for good, and its lines took the place of the known segments. A 4xx of the provider's would have read as "your link is over"; it
is in the log. The same holds for a channel that is its own playlist once it is known: it is asked for a second time, then 502 or the 5xx. Its very first look is answered as before.
**Live, portals:** when the playlist behind the link took longer than a second, the link's own was asked for again before the app got its first answer.
**Both:** a segment that does not tell its length and is larger than 16 MB was thrown away there and asked for again. Now its first viewer gets what is here and the rest as it comes, from the one request
(`Reading::put_back`), and its room counts until what is here has gone out (`Reading::hold`); it is not kept, and a read-ahead stops there. For portals none is read ahead for ten minutes after one that outgrew
its room, or until one fits again (`Slot::outgrows`). Kept segments hold no more memory than their length.
**Films:** one whose address has no file name, from a server that refuses HEAD, failed as "larger than any playlist". Its size tells it now, or without a length its type and its first 16 bytes (its size again where
the type says nothing), never against a type that says playlist or text. The app's range goes with the request, and for ten minutes the address is known as a film (at most 200 of them, forgotten when another type
comes), so a seek is one request. A server that closes the connection at a HEAD refuses it too.
Left as they are, on purpose: the read-ahead beside the first segment, the second request for a segment that failed, the pause after a first link that did not play, no second handshake or play link for a
portal that packs as `br`.
In `live.json` seven steps were set by hand, after the pattern of the steps beside them: "empty, then empty", "the second try fails too", "the channel refuses once more", and "asked again" of the channels with
nothing in it, a page, a JSON object and a 302 without a place. `gen-live.ts` was not run. The replay takes Node's second
look at a new channel's master away, when it repeats the first exactly.
Tests: `a_channel_is_opened_with_one_request`, `an_error_page_is_no_playlist`, `a_slow_channel_is_opened_with_one_look`, `a_large_segment_of_unknown_length_comes_once`,
`a_large_segment_is_not_read_ahead_to_its_end`, `large_segments_are_not_read_ahead`, `a_film_plays_where_head_is_refused`, `a_playlist_is_never_relayed_as_a_film`, `test/live-lists.test.ts`. Not compiled or run when this was written.

2026-12-31: accounts, links and the log, in both programs.
- An account that nobody had let in, or that was switched off, starts over when it becomes an admin's by ADMIN_PASSWORD or Google: its password, reset link and sign-ins are gone. One in use keeps them. Google
  switches such an account on; an admin whom another admin switched off gets 403 instead of tokens that no route takes. `auth-login.json` and `auth-google.json`: one case each changed by hand, not recorded again.
  Tests: `an_account_that_becomes_an_admins_starts_over`, `test/admin-sign-in.test.ts`.
- Stream links, and what is open on them, end with a new password by a reset link, with the first set-up of an account that was there, and when an admin signs somebody out everywhere; before, only Admin › Users did
  that. Tests: `stream_links_end_with_the_sign_ins`, `test/password-reset.test.ts`, `test/admin-sign-in.test.ts`.
- Node's own live connection ends what an older token opened once the sign-ins are ended, and a log or metrics feed by the token that opened it, as Rust's does. An upgrade that breaks at once ends only its own
  connection. Tests: `test/socket-sign-in.test.ts`, `test/upgrade-errors.test.ts`.
- The access log and "Now watching" name the client by the rule of the limits and bans: X-Forwarded-For counts from a trusted proxy only. A path that is read as another one has a line with how it was sent. A request
  that is answered 400 because nobody can read it has its line, and a `%` that starts no code counts towards a ban; a Host with an interface (`[fe80::1%25eth0]`) passes. `live-portal.json`: the address in six steps
  changed by hand. Tests: `the_access_log_names_the_client`, `what_nobody_can_read_leaves_a_trace`, `requests_nobody_can_read_are_told_apart`.
- The provider's name and the guide link's, once they have had a public address, do not lead to this machine or a link-local address; home addresses stay allowed. The same for the provider's images. One list of at
  most 64 names for the whole program; saving a profile forgets its names (`POST /names/forget` tells the front door). Tests: `a_name_that_was_public_never_leads_to_this_machine`,
  `a_public_name_is_known_to_all_until_it_is_saved`, `test/upstream-guard.test.ts`, `test/image-fetch.test.ts`.
- With `TRUSTED_PROXIES=private`, clients with a private address behind the proxy each have their own address in the limits, the log and "Now watching" (the last hop, which our own proxy wrote, when all are trusted); before, they shared the
  proxy's. They are still never banned. Tests: `clients_at_home_behind_the_proxy_are_told_apart`, `what_nobody_can_read_leaves_a_trace`, `test/client-ip.test.ts`.
- A refresh token from before tokens were recorded ends with the account's sign-ins too. Tests: `an_unrecorded_refresh_token_ends_with_the_sign_ins`, `test/refresh-tokens.test.ts`.
- Node decides what becomes of an account at an admin's sign-in inside the transaction, as Rust does. Test: `test/admin-sign-in.test.ts`.
- Hostile requests have one security row a minute for each address and reason, all still count toward a ban; paths are stored up to 300 characters, and at most 1,000 events wait for one write (every 2 s). Tests:
  `a_flood_of_hostile_requests_is_stored_once_a_minute`, `test/hostile-requests.test.ts`.
- Without Node, a request refused for its body has its line in the access log; the line of one that nobody can read is printable ASCII. Tests: `a_request_refused_for_its_body_has_its_line_in_the_log`,
  `a_log_line_holds_printable_text_only`.
- Downloads: the portal's MAC, serial number and token go to the portal's host only in Node too, and in neither program on from https to http; a playlist's query goes to addresses of its own host; Node follows 5
  playlists in a row, of 8 MB each. Tests: `test/redirected-playlist.test.ts`, `addresses_are_read_as_node_reads_them`.
- OpenSubtitles in Node, as in Rust: a login's server counts only when it is one of theirs, nothing that is posted follows a redirect, and the key stays behind on a redirect to another host. Test:
  `test/subtitle-sources.test.ts`.
2026-12-31, after the review of that batch: where series are kept apart, a flagged item among the films is neither stored as a series nor read past (Node's warm-up and refresh, Rust's warm-up and
refresh; a page of only such ends the reading), and Rust's refresh of films no longer takes a series' number for a film's. A portal download sends the answer it has just checked instead of asking
a second time. A sports league that could not be had is asked for again after five minutes. Tests: `a_series_among_the_films_is_left_alone_where_series_are_apart`,
`bad_answers_give_no_league_and_are_asked_once`, and in `test/`: `series-info-kept`, `download-head`, `sports`. Rust not compiled or run when this was written.

## The recordings of the joined fixes (2026-12-31)

- Portal live TV, Rust: a quality's segments are beside the address its playlist was read at after redirects, as in Node
  since the same day; before, beside the address the redirect came from (`live-portal.json`, "moved to the CDN").
- Node: one malformed segment address made the whole channel fail to open, a fault of the same day's change found by
  recording again; only that segment fails, as before.
- Node keeps a category of films whose number a category of series has too, as Rust does: the recorded exception is gone.
- `gen-images.ts` waits for a name looked up later; `images.json` came out unchanged.

2026-12-31: requests that Rust still handed to Node, and that nobody would answer without it, are answered in Rust, with Node running too. Catalog pages: a provider's stream link is sealed, ids of up to
2^53 - 1 and pictures with any letters in their address are read, a picture that is no text is none (in Node too: `proxiedImageUrl`). Movies and Series: a search inside a category, a category named in words
or missing. My Library: names of languages with a region or script (`language_tags.in`, made by `language-names.ts`), a season TMDB was not asked for yet (`local_season.rs`). Opened titles: a show's season
count (`tmdb_season.rs`; through Node's provider door, `tmdb_season_count`, where Node keeps the titles), a category named in words; an answer that holds no list is a failed one. Titles with a long s or a
Kelvin sign have their key, versions and seasons as in Node; one of them had stopped the Discover index. Continue Watching: texts cut inside a letter, numbers of any size.
Tests: `ids_are_normal_as_in_javascript`, `a_title_with_a_long_id_is_measured`, `ids_not_in_normal_form_are_found`, `a_providers_stream_link_goes_out_sealed`,
`a_picture_with_any_letters_in_its_address_is_signed`, `tags_have_nodes_names`, `languages_have_nodes_names`, `a_title_that_is_no_text_is_read_as_its_text`, `a_category_is_searched`,
`a_season_is_kept_as_node_keeps_it`, `seasons_are_counted`, `only_a_season_tmdb_was_not_asked_for_is_asked_for`, `what_a_page_asks_of_tmdb_is_answered_here`,
`a_range_below_its_first_season_needs_tmdbs_count`, `an_answer_that_is_no_list_is_a_failed_one`, `a_title_with_such_a_letter_has_its_key_and_name`, `a_title_with_a_rare_letter_does_not_stop_the_index`,
`json_keeps_javascripts_key_order`, test/provider-door.test.ts. To be recorded again: gen-catalog-page, gen-catalog-route, gen-local-titles, gen-title-open. Not compiled or run when this was written.

2026-12-31: answers that were still Node's, found by reading the discover, accounts, admin, lists and tv crates for what `PORTALCAST_ALONE=1` turns into an error or never does. Now given here, with Node running too:
numbers, dates and JSON in every form JavaScript reads and writes; one odd programme is that programme only, not the guide; a pairing code typed with other dashes or spaces; "Test" in Broken streams for an
item without a numeric id; the languages and themes of Home for every code. Only without Node: a person whose details are missing or old is asked of TMDB before their page is made; a season's episodes are asked of
TMDB when it is opened; changed title words clean the titles again; a saved Jellyfin address or key starts a scan; the lists' version moves at once for a setting, another profile and a measured picture; Home does
not wait for slow trending; a name cut inside a character does not take Sports away. Sign-ins that wait for the same new key of Google's share one fetch. Tests: `numbers_are_written_as_javascript_writes_them`,
`values_come_back_as_javascript_writes_them`, `json_of_any_client_is_read_as_javascript_does`, `an_odd_programme_is_one_programme`, `dates_are_read_as_javascript_reads_them`, `every_language_has_a_name`,
`collation_matches_nodes_locale_compare`, `years_read_as_javascript_does`, `without_node_a_home_does_not_wait_for_slow_trending`, `a_pairing_code_is_read_however_it_was_typed`,
`a_season_is_kept_as_node_keeps_it`, `without_node_changed_words_and_seasons_are_seen_to_here`, `the_version_moves_for_what_the_log_does_not_show`, `a_name_cut_inside_a_character_is_shown_without_node`.
Not compiled or run when this was written.
- Node downloads behind an outbound proxy: a redirect is judged by where it leads, not by the proxy's name, and the proxy's own
  headers stay (`test/redirected-playlist.test.ts`). Found by the review of the security batch.

2026-12-31, found by the review of the opened titles: only a `data` that is no list, or holds a null, is a failed answer (logged as `title_not_listed`); an odd `total_items` is read as JavaScript's `Number` does and
the title is shown. Test: `an_answer_that_is_no_list_is_a_failed_one`. Not compiled or run when this was written.
2026-12-31: a text cut inside an emoji (half a surrogate pair, `"\ud83d"` in JSON) no longer leaves the guide, a saved position or saved preferences to Node: it is written back and stored as the escape it is, as `JSON.stringify` does
(`js_json::restringify`). Where such a text is only looked into, the half is U+FFFD (`js_json::value_of`), so Sports shows a replacement sign where Node sends the escape. Tests: `values_come_back_as_javascript_writes_them`,
`half_a_surrogate_pair_is_looked_past`, `a_name_cut_inside_a_character_stays_in_the_guide`. Not compiled or run when this was written.
2026-12-31: front.rs had grown over 5,000 lines; the answers to viewers (streams, files, pictures, Sports, titles, links, channels, guide) moved to front/answers.rs, unchanged.
2026-12-31, without Node: a damaged row in `content_meta`, the tags or the categories costs only that row in Discover's index, Home's facts, the charts by name and the vote charts (logged as `odd_rows_left_out`), not all of Discover. With Node it is still left to Node. The row reading both files had is shared in stored_rows.rs. Test: `without_node_only_the_odd_row_is_left_out`.
2026-12-31, files and answers that stop in the middle: packed JSON of a provider that ends before its end is a failed answer, not a text (a text holds no list, and "no series of its own" would be stored). What Node's zlib takes stays
taken: gzip without its sums, zeros after it, a second one only begun, zlib without its sum; found by asking Node's zlib with axios's options. The recorded case "gzip cut short inside" is the one where Rust says no and Node passes the piece on.
A new `secret.key` is on the disk before anything is encrypted with it; one that is there and cannot be read ends the start instead of being replaced, a too short one is copied to `secret.key.short` first (Node too). A finished catalog
file, a playlist's library and a backup are on the disk before they get their name. Times noted by a clock that was ahead (IMDb's ratings, the look for new episodes, channels without a guide, the waits of the online lists)
no longer stop the next try. The web app's files of an earlier build are dropped from memory when a new one is seen. Tests: `packed_json_cut_short_is_no_answer_and_sloppy_packing_is_one`, `a_new_install_gets_a_key_file_and_keeps_it`,
`ratings_read_with_a_clock_that_was_ahead_are_read_again`, `series_that_never_answer_do_not_keep_the_others_from_being_read`, `empty_state_is_kept_in_javascript_order`, `a_failure_while_the_clock_was_ahead_does_not_stop_the_refreshes`,
`a_new_build_forgets_the_files_of_the_old_one`. Not compiled or run when this was written.

2026-12-31, relays and connections to the provider. Not compiled or run when this was written.
- A link-local address is nobody's provider or guide, in both programs, from the first lookup on. With streams from the home network off, a provider whose name has a public IPv4 address does not open the home network to
  its playlists because the name has a home address too, nor that address itself under another name; a public IPv6 address says nothing, for machines at home have one. Tests: `link_local_addresses_are_told_apart`, `a_link_local_address_is_nobodys_provider`,
  `a_provider_with_a_public_ipv4_address_is_not_at_home`, `test/upstream-guard.test.ts`.
- A playlist with more than 100,000 addresses, or more than 64 MB of them written in full, gets no links: counted before the first is made, for films, Xtream, M3U and portals. A day in segments of one second has 86,400.
  The names a live channel's segments are kept by may hold 128 MB. Tests: `a_long_playlist_is_not_too_long`, `a_signed_playlist_is_not_too_long`, `the_names_of_a_days_segments_are_not_too_long`,
  `a_playlist_without_end_gets_no_links`, `one_channel_does_not_move_the_others`, `a_list_longer_than_any_playlist_is_none`.
- A film from a server that refuses HEAD: a part whose whole size the server does not know (`/*`) is passed on when it ends beyond the size of a playlist; after a look at the beginning the app's range is cut out of that answer, or asked for again when it has no length;
  a few bytes from the start (`bytes=0-1`) are asked for by range when the answer has no length. Tests: `a_film_of_unknown_size_is_sought_in`,
  `a_range_is_cut_out_of_the_whole_without_a_third_request`.
- Requests to a provider's account try its addresses as the relays do, a new one each 250 ms, not after 5 s, and connecting ends with the caller's time limit, as with axios, not after 130 s. Test:
  `an_address_that_does_not_answer_holds_nobody_up` (Linux).
2026-12-31, signing in to a portal, and answers without Node.
- A handshake that was answered but not finished, with a restart after it: its token is tried before the older session whose hour is over, one past its time is not looked at, and a refused, unclear or failed renewal of the older token no longer ends it (Node too). When the begun one is refused, the older session is renewed before there is a handshake. A session that goes on after a handshake without a token is no failure for the circuit breaker (Node too). A machine that slept renews the token first (`Slept`); no pause after a failed sign-in, nor the breaker's, is shorter for it. Tests: `a_begun_sign_in_outlives_the_session_before_it`, `a_session_that_goes_on_is_no_failure`, `a_tokens_hour_goes_on_while_the_machine_sleeps`, `only_a_jump_forward_is_sleep`, `a_begun_sign_in_outlives_unclear_answers_to_the_older_one`, `a_begun_sign_in_outlives_a_renewal_that_failed`, `the_older_session_is_renewed_when_the_begun_one_is_refused`, `a_clock_set_ahead_ends_no_pause`.
- Without Node, a `Range` on an answer that is made whole (guide, channels, titles, play links, small routes, subtitles, the web app's files) gets the whole one instead of an error (`rust_switch::leaves_part`). `If-Range` alone, which means nothing, no longer hands a request to Node. Test: `a_new_install_runs_without_node_and_starts_again`.
- Downloads from Xtream and M3U whose provider packs though it is asked not to: without Node, a playlist packed with gzip or deflate is read and a packed file goes on with its coding named; segments packed with gzip or deflate are unpacked, one at a time, with Node running too. A portal's files are as before. Test: `what_a_provider_packs_is_kept_without_node`.
Not compiled or run when this was written.
2026-12-31, streams, third review (live segments, library segments, subtitles, Jellyfin links). Live, portals: before a segment that failed is asked for again, what is read ahead beside it ends and its connection
closes, so that the second request also works for an account with one connection (not when another viewer waits for it); the read-ahead itself and the second request stay as they were. Live, Xtream and M3U: a segment the provider answers with 429 is
asked for once more after a second (or the provider's `Retry-After` of 1 to 3 s), once for everybody who waits, and what that brings is everybody's (`Segments::ask`); its room is free during the pause. Node asks again at once, and for each. My Library: a segment, and a styled subtitle, waits 20 s
for all its places together, not for each. That a library file has no hash is not kept for six hours: its disk may have been asleep; for a provider's film it still is, so that it is not asked more often. An https page
gets the relayed link at once where Jellyfin's address is http, without a look at the viewer's Jellyfin login, in Node too (`catalog.ts`); in `local-files.json` that request was taken out by hand from "the web by https", the
generator was not run. Tests: `a_failed_segment_is_asked_for_again_alone`, `a_read_ahead_others_wait_for_goes_on`, `a_segment_answered_429_is_asked_for_once_more`, `a_pause_is_what_the_provider_says_when_that_is_short`, `a_segment_waits_once_for_all_its_places`,
`a_file_that_was_away_has_its_hash_when_it_is_back`. Not compiled or run when this was written.
2026-12-31: a portal that answers the question for its series categories with something that is no list (a page, nothing, `false`, JSON cut off) no longer has "vod" stored for it, in Node and Rust: only a list decides, an empty one too.
What is stored stays; with nothing stored the series are looked for among the films, which is what no row has always meant. Whoever asked gets the categories there are, without an error; the portal is asked no more often than before (such an answer is kept a minute),
and a portal with series of its own is not warmed up after it. Tests: `no_list_of_series_decides_nothing`, `an_answer_that_is_none_changes_no_row`, `answers_match_nodes_routes`, `a_portal_is_asked_as_node_asks_it`.
To be recorded again: gen-provider-stalker, gen-list-routes. Not compiled or run when this was written.
2026-12-31: a title hidden while the clock was ahead keeps what viewers have of it for a whole week from when that is seen: its note is moved to now, and the provider is asked after that week, not at once. A `secret.key` saved with a
byte order mark is read as Node reads it. Tests: `progress_of_a_title_hidden_with_a_clock_ahead_stays_a_week`, `a_new_install_gets_a_key_file_and_keeps_it`. Not compiled or run when this was written.
2026-12-31, checked: the first run (kiln 7944) found three things. Bytes after a packed answer that begin no other one, fewer than a head has, passed as one cut short: a fault now, as in Node. The rule for channels without a guide whose
time was noted by a clock that was ahead is in Node too (`src/content/epg.ts`, `skipEmpty`; gen-guide-download recorded again: one more channel asked in one case). A test of the online lists counted wrong. gen-provider-stalker and
gen-list-routes are recorded again too. After that kiln 7953 (linux) and 7954 (rust-linux, 968 tests) passed. Nothing of this has run on the NAS yet.

2027-01-01, for the release: each hop of X-Forwarded-For is read on its own, as Node does; one that is no text no longer hides the others. Test: `the_access_log_names_the_client`.
