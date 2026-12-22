# Rust server plan

Status (2026-12-05): Phase 0 and 1 done, Phase 2 (accounts) under way, all on beta and live on the NAS. Current state: "Where it stands" below; what each step did: `rust-server-history.md`.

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

- **kiln (Rumble):** a Rust toolchain in the vault (rustc/cargo with the linux x64 gnu and musl targets) and a vendored crate set for `Cargo.lock` (done: Cargo.lock and package-lock.json are kiln [inputs]). To be asked when Phase 0 starts.
- **Owner:**
  - Approve this order.
  - Approve the `rust/` folder.
  - Each phase's beta on the NAS and TV, as today.


## Where it stands (2026-12-22)

How each step was done and checked: `rust-server-history.md`. This section only says what is
true now; update it in place and add the step to the history.

**Rust owns** (rust/src):

| Area | Files |
|---|---|
| Front door: holds `PORT`, starts Node behind it, streams everything else to it, WebSocket pass-through | front.rs |
| Request gate: client address, bans, hygiene, rate limits, `security_events` | security.rs, control.rs, client_ip.rs, hygiene.rs |
| Route gate: who may reach each API route (`x-portalcast-access`) | route_gate.rs |
| Web app files | web_app.rs |
| Database schema before Node starts; server secret; login tokens; checked nightly backups | schema.rs, secret.rs, backup.rs |
| Reading Node's catalog snapshot file in three tiers: named sections held, a capped block cache, the file | catalog_file.rs |
| The "All Movies" / "All Series" list, browsed or searched: visible lists from the snapshot, content overrides | catalog_all.rs |
| Ranked title search over the snapshot's packed index (prefixes, any word order, one typo) | catalog_search.rs |
| What each item of those pages gets: stored details and signed image addresses, the title group's rating, title key and clean name (with the profile's title words from the answer stamp), video info | catalog_page.rs, title_clean.rs |
| Those pages' whole answers: the snapshot file kept open (2 s look for a newer one, 8 MB block cache), a read-only connection of its own, the list kept until a list, override or genre changes | catalog_route.rs |
| A title's details: its fields (another version's where it has none), cast and crew | title_details.rs |
| Discover: its index (about 4 MB, rebuilt in the background when titles, tags or genres change; the old one answers meanwhile, never kept for a year), cards and versions, "More like this", "Because you watched" | discover_index.rs, cards.rs, similar.rs, viewer.rs; routes in discover_route.rs |
| Home: its rows (facts of every title about 4 MB, a viewer's rows kept until their Home version moves), themes, charts over the online lists Node fetches and sends (`POST /home/online`) | home.rs, home_facts.rs, home_themes.rs |
| Cast pages, people search and the People tab (its columns held, 8-12 MB estimated) | person.rs, people_search.rs |
| A viewer's Continue Watching, My List, Watched, Not interested | progress.rs, viewer.rs |
| One provider category browsed, from the snapshot, while its list is fresh | catalog_category.rs |
| Provider lists changed since the snapshot, read once from the cache and kept packed (at most 40 MB) | catalog_changed.rs |
| What a viewer changes: progress, watched, "Not interested", preferences, clear history, on a connection of its own; the Home version counted with Node's part | viewer_writes.rs, home_version.rs (Node: src/infra/viewerSync.ts) |
| The TV guide: read once when it changes, packed (21-24 MB estimated for 550k programmes), windows of the current hour kept compressed | guide.rs |
| Sports: games matched to channels over the guide, the leagues list; Node fetches the league files and sends them (`POST /sports/leagues`) | sports.rs, sports_match.rs, sports_leagues.rs (Node: src/infra/sportsOnline.ts) |
| Stream links: who holds them. Node still makes them and serves the streams; each goes to Rust at once (`POST /tokens/put`), Rust resolves it and tells Node in `x-portalcast-stream`. `RUST_LEAVE=tokens` keeps them in Node | stream_tokens.rs, stream_events.rs (reports, used once the relays move) (Node: src/infra/streamTokenOwner.ts) |
| Pictures: TMDB images, portal images and the signed image proxy, with the disk cache shared with Node (Node evicts). Installs with an outbound proxy or own certificates: Node | image_relay.rs, image_cache.rs, sniff_image.rs, upstream.rs (checked connections, also for the later video relays), private_address.rs (Node: src/infra/upstreamGuard.ts upstreamFacts) |
| Streams passed on: `/api/proxy/stream` and `/api/proxy` (films, episodes, parts, their playlists and a channel's second playlist). Still Node: `/api/v2/download`, `/portal/proxy`, portal commands, installs with an outbound proxy. `RUST_LEAVE=relays` (all) or `playlists` leaves them to Node | stream_relay.rs, stream_playlist.rs, hapi_bytes.rs, stream_events.rs |
| Live channels of Xtream and M3U providers (`/live.m3u8`, `/player`): each segment fetched once for everyone watching. `allowDirectStreams`: Node. `RUST_LEAVE=live` leaves all to Node | live.rs, live_channel.rs, live_segments.rs |
| Live channels of Stalker portals; the portal's session and its links stay in Node (`POST /__front/channel-link`, `/__front/active-channel`), one link per channel for everyone waiting. `RUST_LEAVE=portal-live` | live_portal.rs (Node: src/infra/liveCalls.ts) |
| The Live TV list with its links; kept per viewer and network for 4 hours, remade when the channel tables change. `RUST_LEAVE=channels` leaves it to Node | channel_list.rs, channel_order.rs (name order as localeCompare, table made by gen-channel-order.ts) |
| My Library in movies, series, searches (its matches first), seasons, episodes, versions, and its signed picture addresses everywhere. The pictures and files themselves: Node | local_titles.rs, local_art.rs |
| Links to films and episodes (`/api/v2/movie-link`, `/api/v2/download-link`). The provider is asked through Node (`POST /__front/provider`), whose session, pace and sharing stay there. My Library's files: Node. `RUST_LEAVE=links` | play_link.rs, sealed_cmd.rs, provider_door.rs (Node: src/infra/providerDoor.ts) |
| An opened title: a film's files, a show's seasons and episodes, parts and doubles merged, kept 24 h in content_cache (`*-detail-v2:*` rows are Rust's; Node writes one only for a request left to it). `RUST_LEAVE=titles` | title_open.rs, season_merge.rs, episode_info.rs (Node: src/infra/titleCalls.ts removes a title that is gone) |
| Small routes: portal health, provider key and expiry, reported video sizes, the viewer's own subtitle accounts. `RUST_LEAVE=small` | small_routes.rs, media_info.rs, subtitle_accounts.rs |
| The nightly clean-up: expired rows by age, the image folder by size. Nothing is deleted while the clock cannot be believed, and a table whose rows are all old is kept. Node starts it (`POST /cleanup/*`) | cleanup.rs |
| My Library's pictures and files, from its folders or from Jellyfin, and the links to them. Only files its tables name, inside its own folders after links are followed. What needs ffmpeg (HLS, ass subtitles, a picture's first scaling): Node. `RUST_LEAVE=library` | local_files.rs, local_images.rs, jellyfin_relay.rs |
| Clients of the providers, written and **switched off** (`Power::Off`): nothing here asks a provider yet. All of a provider's traffic moves at one restart, never per route: two programs with a session each can lock an account | provider_stalker.rs, provider_wire.rs, provider_pace.rs, provider_profile.rs, provider_ids.rs, provider_json.rs, provider_counts.rs |
| Subtitles: tracks inside films (ffprobe and ffmpeg, which only ever get an address of this server), searches at the three sites and Jellyfin, files, the ones kept on. `RUST_LEAVE=subtitles` | subtitles.rs, media_probe.rs, subtitle_search.rs, subtitle_choices.rs, subtitle_text.rs (Node: src/infra/frontKeys.ts hands over the built-in key) |
| Counting: per route, how often Rust answered and how fast, and why it left the rest to Node; one `routes` log line an hour | left_to_node.rs |
| hapi's answer envelope, and Node's GET caching (ETag, max-age, 304) | api.rs |

**Routes Rust answers** (front.rs ANSWERED, ANSWERED_GET, ANSWERED_OPEN_GET, CACHED):

- POST /api/auth/: refresh, logout, login, google, jellyfin, device/code, device/poll, device/authorize
- GET /api/user/profile
- GET /api/auth/: google/client-id, jellyfin/enabled, setup/status
- GET /api/v2/movie-groups, /api/v2/series-groups, /api/v2/groups (cached 600 s; `?all=true` stays with Node)
- GET /api/v2/discover/: facets, browse, rows, similar, variants, recommendations; /api/v2/people, /people/{id}, /search/people
- PUT and DELETE /api/user/progress, /watched, /hidden; GET /api/user/hidden; PUT /api/user/preferences; POST /api/user/clear-history (Node: sports leagues lists)
- GET /api/v2/sports, /api/v2/sports/leagues
- GET /api/v2/epg, /api/v2/epg/window (a Range request: Node)
- GET /api/v2/home (its own ETag; Node while an online list is missing or past its time)
- GET /api/user/: progress, list, list/ids, hidden/cards, watched; PUT and DELETE /api/user/list/{id}
- GET /api/v2/movies, /api/v2/series with one provider category, no search
- GET /api/v2/discover/details (cached 600 s; a local-library title's art stays with Node)
- GET /api/v2/movies, /api/v2/series with `category=*`, browsed or searched, no title (cached 60 s; a year at the current `v`; a search while local-library titles are present stays with Node)

**How a route moves:** a generator (rust/tests/cases/gen-*.ts) runs the real Node handler and
records the answers; the Rust port must give the same bytes, and leaves to Node every input it
cannot answer the same way (query strings, bodies, HEAD, numbers past 2^53, and the like).
Values that live in Node's memory (iptv state, catalog and home versions, isPortal, the
profile's channel groups, the title words title cleaning uses) reach Rust in the answer stamp (src/infra/answerStamp.ts).

**Next:** Phase 4, the catalog, first (owner, 2026-12-14: lower Node's memory). Measured on a
copy of the live database (2026-12-14, a script, no server), what Node holds after start:

| | RSS |
|---|---|
| Node, its modules, the database and settings | ~140 MB |
| The catalog snapshot (one buffer: text pool 118 MB, columns ~95 MB) | +213 MB |
| Building the Discover index (heap +11 MB, the rest SQLite's cache and the build's native memory) | +112 MB |
| SQLite's memory-mapped database file (256 MB per connection; file pages, given back under pressure) | +~150 MB |

Small routes do not lower this; the catalog's readers moving to Rust does, once Node no longer
loads the snapshot. The plan:

1. Rust reads Node's snapshot file in three tiers (done, steps 12-14; owner, 2026-12-15:
   memory decided by use): (1) the sections a route needs on every request are held, named
   when the file is opened; (2) everything else goes through a cache of 16 KB file blocks with
   a cap (planned default 32 MB, an Admin setting, its hit rate shown in Admin), dropping the
   least recently used; (3) the file, read with positional reads. Which sections are held is
   decided as each route moves. Their sizes in the live file (2026-12-14 copy, from its
   header): title search (search.*) ~9 MB, people search (ps.*) ~17 MB, copy order and
   ids (copy.byId, copy.byGroup, copy.id) 1.5 MB, a number column of a copy 0.5-1 MB, tags
   ~4.5 MB, text starts (pool.start) 11 MB, the text itself 107 MB (never held whole).
2. The "All Movies" / "All Series" pages and search (the list without a search is done, step
   15; each item's changes, step 16; the route, step 17; search, step 18: done) (/api/v2/movies, /api/v2/series with
   `category=*`), with Node's answers recorded as before. A page answer is built from, each a
   piece to port with its own recorded cases, in this order: the view (views.ts: browse
   order, overrides, lists written since the build), title search (the snapshot's index,
   searchIndex.ts normalizeText), the title key and clean name (titleClean.ts, with the
   profile's title words), the group's details and rating (shared.ts withGroupData,
   groupDataFor), artwork URLs for the caller's origin (enrichArtworkFromTmdbRaw,
   stripUpstreamFields), video info (mediaInfo.ts), version labels on search
   (versionLabel.ts) and local-library matches first (library/catalog.ts localSearch).
3. Title details (step 19), then Discover, cast pages, people search and the viewer's lists (step
   20): done. These read a few rows each from the database (Node's own fallback reads, same
   answers), over the Discover index; the channel logos on cards are Node state and come in the
   answer stamp. Home (step 21): done. Next: Node stops
   loading the snapshot, by rust-node-light-plan.md.
   then Discover's ranking and facets (discoverIndex.ts, rebuilt from the snapshot in Rust).

   Search follows RFPUnited's rfpu_search (asked 2026-12-14): one file per build, replaced
   only by rename, checked at open and picked up when a new one appears; sorted term tables
   searched by binary search (no FST); postings per term, delta + varint; typos by edit
   distance over the vocabulary; prefix completion on the last word only. Its index is
   memory-mapped (RSS 111 MB for a 148 MB file: the mapped pages count as the process's).
   Ours is read with positional reads instead: the same pages sit in the shared file cache,
   the process holds almost nothing, and no `unsafe` is needed.
4. Node stops loading the snapshot and building the Discover index; Rust builds the snapshot
   itself (builder.ts) and Node's catalog code goes.

Then, as before: the `/api/user` reads (each needs a Node fix first: `hidden` is kept in a cache
a profile save doesn't clear; `opensubtitles` needs the built-in key), settings writes with
Admin › Settings, users, profiles and user management, and the routes that write watch history
(Node keeps viewers in memory).

**Open questions for the owner** (kept as Node does them until decided):

- A disabled account with a valid token can approve a pairing code.
- An admin email signs in with Google even when that account is disabled.
