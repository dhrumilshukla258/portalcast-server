# Rust server plan

Goal: the PortalCast server becomes one Rust program, one area at a time. Nobody who runs PortalCast has to do
anything: same data folder, same database, same logins, same `/api/v2` answers, same Docker image name, same native
packages. What each step did and how it was checked: `rust-server-history.md` (append only). Crates and local
checks: `rust-dependencies.md`.

The model is Coplan's server (coplan-events-server), which went the same way: a Rust front that serves the web UI and
forwards everything else to Node, then the SQLite layer, then the routes group by group until Node is retired.

## Baseline

Measured on the NAS before the move (2026-11-20, not re-checked): CPU about 0 % (the server mostly waits on
portals), about 830 MB RAM, answers already in milliseconds. Node holds hapi, socket.io (casting receivers, active
devices, admin log stream, portal metrics, preference pushes), SQLite through Sequelize, worker threads for the
catalog snapshot, the people index and the IMDb index, and ships as a ghcr Docker image (node:26-alpine + ffmpeg)
and native packages with a Node launcher.

What Rust gives: less memory, a smaller image, instant start, no event-loop stalls, cheap concurrent streams. It does
not change much the time one request takes. Small NAS and Pi installs gain most.

## Formats that stay byte-compatible

Nobody is logged out and no data is converted:

- **Passwords:** PBKDF2-SHA512, 64-byte key, hex salt, stored iteration count (`auth/password.ts`, `rust/crates/base/src/password.rs`).
- **Tokens:** HS256 JWT keyed by `JWT_SECRET` or the data folder's `secret.key` (`auth/jwt.ts`, `infra/serverSecret.ts`). Refresh tokens and device codes are rows in the same DB.
- **Provider credentials:** AES-256-GCM (`auth/crypto.ts`).
- **`xtream_cache` values:** zlib deflate (`services/xtreamCache.ts`).
- **SQLite:** the same file in WAL mode, used by both servers under the table rule below.
- **HTTP:** every JSON shape, header (`ETag`, `Cache-Control`, `X-IPTV`), status code and error body clients read.
- **socket.io:** v4 for the web app, over long polling only (`rust/crates/accounts/src/live_connection.rs`); every web bundle starts with polling, and no upgrade is offered.

## How the move works: Rust in front, Node behind

```
client --> Rust (public port) --> areas Rust answers
                  \-----------> everything else forwarded to Node (Unix socket in a private folder; loopback port on Windows)
```

1. Rust holds `PORT`, starts Node as a child and stops with it. Image, packages and env vars are the same from the user's side.
2. **A route moves** with a generator (`rust/tests/cases/gen-*.ts`) that runs the real Node handler and records its answers; the Rust port must give the same bytes and leaves to Node every input it cannot answer the same way. Regenerate when the Node side changes. Write routes move the same way (a write cannot be done twice to compare).
3. **Tables:** exactly one server writes a given table at any time. Rust creates the schema before Node starts; Node never alters tables (`src/db/index.ts`).
4. **Memory:** data kept in memory (catalog snapshot, people index, guide, sports) moves with every route that reads it, so the two servers never keep two copies. Values only Node knows reach Rust in the answer stamp (`src/infra/answerStamp.ts`).
5. **Node's code for an area stays** as the way back until the owner decides to delete it.

### Ways back

- **Without Node (off):** `PORTALCAST_ALONE=1` starts no Node (`rust/src/alone.rs`, `start_up.rs`). Every switch counts as "rust"; `RUST_LEAVE`, or a certificate, key or proxy address that cannot be used, ends the start with a line that says so; HTTPS (`tls_listener.rs`), an outbound proxy (`outbound_way.rs`) and `NODE_EXTRA_CA_CERTS` (`http_out.rs`) are followed here then, and `NODE_TLS_REJECT_UNAUTHORIZED=0` is not (one line says so); what only the `.env` file has is taken from there. The catalog's packed copy is always kept, whatever `catalogSnapshot` says. What an area leaves for want of Node gets an answer that fits (`answer_to`: 400, 502, 503), a path nobody has 404, and the few routes only Node had (`LEFT_OUT`) 501, counted in the `routes` line (`no_node`); each kind is named once (`nobody_answers`). `allowDirectStreams` has no effect. The daily clean-up is started by `alone.rs`. Taking the variable out is the way back.
- **HTTPS:** with `TLS_CERT_PATH` and `TLS_KEY_PATH` Node serves the port alone, as ever. `PORTALCAST_TLS=rust` puts Rust in front there too; taking it out is the way back.
- **One area:** `RUST_LEAVE=<area,...>` in the service's environment leaves it to Node at the next start. Areas: `tokens`, `relays`, `playlists`, `live`, `portal-live`, `channels`, `links`, `titles`, `small`, `library`, `subtitles`, `sockets`, `downloads`, `local-hls`, `jobs`, `imdb`, `online`, `accounts`, `settings`, `users`, `content`, `profiles`, `failures`, `figures` (what each covers: the table below).
- **No Rust at all:** `command: ["node", "dist/server.js"]` in the compose service.
- **Previous image:** note the running image's digest before a deploy and put it back in the `image:` line.
- Rust's database changes are additive (tables, columns, indexes); the previous image runs on them unchanged.
- Settings that keep Node's old behaviour for the catalog: `catalogBuild`, `catalogHold`, `discoverHold` (docs/skill-catalog-snapshot.md).

### Log lines after a deploy

Expected once at start: `{"event":"secret",...}`, `front_listening`, then Node's start-up. Should not appear: `schema_failed` (a schema step failed; Node tries its own), `Migration: added ...` from Node (Rust's schema setup missed something), `secret_failed` (Rust could not read or write secret.key: without Node the server ends, with Node it is logged and Node decides), `database_unavailable` (Rust could not open the database), `forward_failed` (a request could not reach Node), `front_waiting_for_node` repeating (Node is not starting). Once an hour a `routes` line counts per route how often Rust answered and why it left the rest to Node.

## Choices

`hyper` without a framework, `rusqlite` with bundled SQLite (one writer, read-only readers on the blocking pool), `rustls` for outbound HTTPS, `unsafe` forbidden (`Cargo.toml`), edition 2024, the toolchain pinned in `rust-toolchain.toml` and kiln.toml, the portable toolchain under `.cache/rust` with Zig as the C compiler. Release profile: `Cargo.toml` (baseline §7). Indexes are laid out by their data (flat arrays, string arenas with offsets, integer ids; `peopleSearch.ts` is the reference). Crates and why: `rust-dependencies.md`.

## Where the code lives

A `rust/` folder inside this repo: `Cargo.toml` at the root, the program in `rust/src`, its parts as crates in `rust/crates`, tests in `rust/tests`. Beta and main, releases and the ghcr image stay as they are; every beta tag ships both halves. When Node is gone, `src/` is deleted and `rust/` becomes the root. Splitting it into crates, so a change compiles less, is under way: `rust-crates-plan.md`.

## Phases

| # | Area | Contents | State |
|---|---|---|---|
| 0 | Front door | Public port, Node child, web app files, health, WebSocket pass-through | done |
| 1 | Database and settings | Schema, secret, settings, checked backups | done |
| 2 | Accounts | Sign-in, Google, pairing, refresh tokens, route gate, viewer profile | sign-in and gate done; users, profiles, user management, security events API, email still Node |
| 3 | Streaming | Stream relays, live channels, stream tokens | answered in Rust (table below); stream failures, ffmpeg transcode, `/portal/proxy`, `/api/v2/download` still Node |
| 4 | What clients read | Catalog and its pages, Discover, Home, people, sports, guide, images, titles, links, My Library | answered in Rust; Node's catalog memory: see Next |
| 5 | Enrichment and jobs | TMDB, IMDb matching, enrichment, title cleaning, subtitles, Jellyfin source, library scanner, job runner, downloads | subtitles and the library's files done; the rest Node |
| 6 | Providers and admin | Stalker, Xtream, M3U, portal cache, pace and health, content manager, admin pages | Stalker client written and switched off; the rest Node |
| 7 | Node gone | Delete `src/`, the Node launcher and the sqlite3 prebuild; image becomes Rust binary + ffmpeg | open |

### Guide fixes that go with Phase 4 (open)

The provider's guide is wrong for some channels. An admin can give a channel the guide of another one, or none (`guide_choice.rs`; `skill-profiles-epg.md`). Open:

- **Two channels' guides merged into one.** Today's fix is "none" for that channel, or Admin > Settings > Sports, "channels not used" (`sportsExcludedChannels`), which keeps its guide. Detecting it automatically needs care: on the measured guide a quarter of the channels with a guide have overlapping programmes, so overlap alone cannot be the rule. Candidates, measured before choosing: a track of the guide that matches another channel's guide exactly; a news or business group never hosting a match.

### After Node is gone: plot-based "More like this" (open)

Today's "More like this" scores people, genres and ranks (`similar.rs`). A plot-based version would be built in the background, never per request: TF-IDF over overview + tagline, plus people and genres, through an inverted index; each title keeps its top ~30 neighbours as packed ids (about 12 MB for 100k titles), saved to a file so a restart does not rebuild; a personal Home row merges the neighbour lists of recent titles. No external API (privacy). A local embedding model only if TF-IDF falls short, as an Admin setting that is off by default. Measure before it ships: build time on the NAS, resident memory, request p50/p95.

## Rules every phase keeps

- **Clients:** no client changes are needed. A bug found on the way ships as a separate, tested change in every client.
- **Measurements:** p50/p95 latency, peak memory, binary/image size, stream start time, before and after, recorded in the history. No phase may be slower or use more memory.
- **Tests:** each area's cases are recorded from Node by a generator and replayed byte for byte in Rust (kiln `rust-linux`).
- **Security:** no `unsafe`; every outbound URL and redirect is checked as before; `TRUSTED_PROXIES` behaves the same; gitleaks before every commit and push.
- **Existing installs:** upgrade by pulling the image or installing the package, nothing else. Older TV app versions keep working.

## Where it stands (2026-12-22)

How each step was done and checked: `rust-server-history.md`. This section only says what is
true now; update it in place and add the step to the history.

**Rust owns** (rust/src):

| Area | Files |
|---|---|
| Front door: holds `PORT`, starts Node behind it, streams everything else to it, WebSocket pass-through | front.rs; its longer answers to viewers: front/answers.rs |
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
| Home: its rows (facts of every title about 4 MB, a viewer's rows kept until their Home version moves), themes, charts over the online lists (next row) | home.rs, home_facts.rs, home_themes.rs |
| Cast pages, people search and the People tab (its columns held, 8-12 MB estimated) | person.rs, people_search.rs |
| A viewer's Continue Watching, My List, Watched, Not interested | progress.rs, viewer.rs |
| One provider category browsed, from the snapshot, while its list is fresh | catalog_category.rs |
| Provider lists changed since the snapshot, read once from the cache and kept packed (at most 40 MB; past that Node answers, and without Node the list as the catalog file has it) | catalog_changed.rs |
| What a viewer changes: progress, watched, "Not interested", preferences, clear history, on a connection of its own; the Home version counted with Node's part | viewer_writes.rs, home_version.rs (Node: src/infra/viewerSync.ts) |
| The TV guide: read once when it changes, packed (21-24 MB estimated for 550k programmes), windows of the current hour kept compressed; what an admin chose per channel laid over it | guide.rs, guide_choice.rs (Node: src/content/guideChoice.ts) |
| Sports: games matched to channels over the guide, the leagues list; the league files: the row "Online lists" | sports.rs, sports_match.rs, sports_leagues.rs (Node: src/infra/sportsOnline.ts) |
| Stream links: who holds them. Node still makes them and serves the streams; each goes to Rust at once (`POST /tokens/put`), Rust resolves it and tells Node in `x-portalcast-stream`. `RUST_LEAVE=tokens` keeps them in Node | stream_tokens.rs, stream_events.rs (reports, used once the relays move) (Node: src/infra/streamTokenOwner.ts) |
| Pictures: TMDB images, portal images and the signed image proxy, with the disk cache shared with Node (Node evicts). Installs with an outbound proxy or own certificates: Node | image_relay.rs, image_cache.rs, sniff_image.rs, upstream.rs (checked connections, also for the later video relays), private_address.rs (Node: src/infra/upstreamGuard.ts upstreamFacts) |
| Streams passed on: `/api/proxy/stream` and `/api/proxy` (films, episodes, parts, their playlists and a channel's second playlist). Still Node: `/portal/proxy`, portal commands, installs with an outbound proxy. `RUST_LEAVE=relays` (all) or `playlists` leaves them to Node | stream_relay.rs, stream_playlist.rs, hapi_bytes.rs, stream_events.rs |
| Live channels of Xtream and M3U providers (`/live.m3u8`, `/player`): each segment fetched once for everyone watching. `allowDirectStreams`: Node (without Node: no effect). `RUST_LEAVE=live` leaves all to Node | live.rs, live_channel.rs, live_segments.rs |
| Live channels of Stalker portals; the portal's links come from the side that asks it (Node: `POST /__front/channel-link`, `/__front/active-channel`), one link per channel for everyone waiting. `RUST_LEAVE=portal-live` | live_portal.rs (Node: src/infra/liveCalls.ts) |
| The Live TV list with its links; kept per viewer and network for 4 hours, remade when the channel tables change. `RUST_LEAVE=channels` leaves it to Node | channel_list.rs, channel_order.rs (name order as localeCompare, table made by gen-channel-order.ts) |
| My Library in movies, series, searches (its matches first), seasons, episodes, versions, and its signed picture addresses everywhere. The pictures and files themselves: Node. A season TMDB was not asked for yet is asked for before the page is made, by Rust where it keeps the titles, else through Node | local_titles.rs, local_art.rs, local_season.rs, tmdb_season.rs |
| Links to films and episodes (`/api/v2/movie-link`, `/api/v2/download-link`). The provider is asked by the side that asks it (Node: `POST /__front/provider`). My Library's files: Node. `RUST_LEAVE=links` | play_link.rs, sealed_cmd.rs, provider_door.rs (Node: src/infra/providerDoor.ts) |
| An opened title: a film's files, a show's seasons and episodes, parts and doubles merged, kept 24 h in content_cache (`*-detail-v2:*` rows are Rust's; Node writes one only for a request left to it). `RUST_LEAVE=titles` | title_open.rs, season_merge.rs, episode_info.rs (Node: src/infra/titleCalls.ts removes a title that is gone), tmdb_season.rs (how many seasons a show has, asked only where a part's numbers depend on it) |
| Small routes: portal health, provider key and expiry, reported video sizes, the viewer's own subtitle accounts. `RUST_LEAVE=small` | small_routes.rs, media_info.rs, subtitle_accounts.rs |
| The live connection (`/socket.io/`): sign-in on it, devices, casting, `config_changed`, `preferences_changed`, the admin's log and portal feeds. Our own polling server, no WebSocket. Node sends what it has to tell (`POST /live/push`) and asks for the device count; it is told who holds the connection in `PORTALCAST_LIVE`. `RUST_LEAVE=sockets` leaves all of it to Node's socket.io | live_connection.rs, engine_polling.rs (Node: src/services/liveSender.ts) |
| The nightly clean-up: expired rows by age, the image folder by size. Nothing is deleted while the clock cannot be believed, and a table whose rows are all old is kept. Page answers and the image folder are jobs (next row); the rest Node starts once a day (`POST /cleanup/daily`) | cleanup.rs |
| Online lists: TMDB's trending, each country's cinema and streaming lists, on-air, Netflix's Top 10 file (read as a stream), kept in `online-lists.json` over a restart; Sports' league files, hourly. Where a Home is still made by Node it asks for the lists here (`POST /home/want`); Node hears which lists there are for the Home version it writes (`POST /__front/home-stamps`). Node is told who fetches in `PORTALCAST_ONLINE`. `RUST_LEAVE=online`, an outbound proxy, own certificates or a time zone Rust cannot read: Node fetches and sends them (`POST /home/online`, `/sports/leagues`) | online_lists.rs, tmdb_http.rs, sports_fetch.rs, sports_skip.rs (Node: src/content/onlineFromRust.ts) |
| The nightly jobs: backup, integrity counts (Node repairs its tables when asked, `POST /__front/jobs-repair`), image folder, poster pre-fill, page answers, at the server's local hour. One queue for both programs: Node's own jobs wait for their turn in it. Node is told who has them in `PORTALCAST_JOBS`. `RUST_LEAVE=jobs`, or a time zone Rust cannot read (Windows, no zone files; log line `jobs_left_to_node`): Node has all | jobs.rs, local_time.rs, integrity.rs, poster_prefill.rs, backup.rs (Node: src/services/jobsRust.ts) |
| My Library's pictures and files, from its folders or from Jellyfin, and the links to them. Only files its tables name, inside its own folders after links are followed. Pictures are sent from copies in the image cache folder, so that no page waits for the library's disk or Jellyfin; they are made ahead after each scan (docs/skill-local-library.md "Artwork sizes"). What needs ffmpeg: below. `RUST_LEAVE=library` | local_files.rs, local_images.rs, picture_sizes.rs, jellyfin_relay.rs |
| Clients of Stalker and Xtream providers, wired in and **off** unless `PORTALCAST_PROVIDER=rust`. Then all of a provider's traffic is Rust's, Node's routes, jobs and downloads included: two programs with a session each can lock an account. (docs/skill-stalker-provider.md "Which side asks the portal"). M3U playlists have a value of their own, `PORTALCAST_M3U=rust`, off too (docs/skill-m3u-provider.md) | provider_side.rs (which client, the switch, the lock), provider_stalker.rs, provider_xtream.rs, provider_m3u.rs, provider_m3u_parse.rs, provider_xmltv.rs, provider_downloads.rs, provider_wire.rs, provider_http.rs, provider_brake.rs, provider_pace.rs, provider_profile.rs, provider_ids.rs, provider_json.rs, provider_values.rs, provider_counts.rs (Node: src/providers/rust.ts) |
| The provider's lists: channels, categories, films and series of each category, seasons and episodes, the guide's download, the daily comparison, the refresh routes. Wired in and **off** unless `PORTALCAST_LISTS=rust`, which needs `PORTALCAST_PROVIDER` and `PORTALCAST_M3U` on too (log line `lists_kept_by`). One side writes them (docs/skill-xtream-provider.md "Which side keeps the lists") | list_side.rs (what runs when, Node's questions), list_store.rs, list_source.rs, list_warm.rs, list_catchup.rs, list_day.rs, list_routes.rs, guide_download.rs (Node: src/content/listsFromRust.ts, src/infra/listCalls.ts) |
| The titles of the catalog: matching and filling in, fix-ups, My Library's scan and Jellyfin, cast lists, dates and new episodes, matching by IMDb, channel logos, the catalog's file and version, Admin's pictures, matches, merges and libraries (`rust/src/title_side.rs`). Wired in and **off** unless `PORTALCAST_TITLES=rust`, which needs `PORTALCAST_LISTS=rust`, the jobs here, none of `titles-admin`, `jobs`, `imdb` in `RUST_LEAVE`, and no outbound proxy (else Node keeps them; the log line `titles_kept_by` says what is missing) | title_side.rs (what runs when, the version, Node's questions), enrich_run.rs, enrich_sources.rs, enrich_fixups.rs, match_fix.rs, title_store.rs, title_people.rs, people_jobs.rs, library_scan.rs, jellyfin_sync.rs, catalog_keeper.rs, channel_logos.rs, admin_titles.rs, admin_libraries.rs (Node: src/content/titlesFromRust.ts, src/infra/titleSideCalls.ts) |
| A film or an episode as a file to keep (`/api/v2/download`): opened with its link alone, sent as it arrives, a playlist's segments as one file; the provider's connection ends with the app's, or after 15 minutes in which the app takes nothing. A paused download goes on by `Range` and `If-Range`, never on two connections at once. `RUST_LEAVE=downloads` | downloads.rs, provider_downloads.rs (a portal's files) |
| What My Library needs ffmpeg for: the browser fallback (`/api/local/hls/*`), ass and ssa subtitles. Wired in and **off** unless `PORTALCAST_LOCAL_HLS=rust` (`RUST_LEAVE=local-hls` also leaves it). A segment is read whole into bounded memory in the pieces ffmpeg gave (so its place is free when ffmpeg ends, and only a whole one is answered; one too long to keep is sent as it comes, for no cache), 4 segments in all and one per link; segments, subtitles, pictures and keyframe readings share 2 to 6 places by cores, viewers before background (ffmpeg_slots.rs); the stream conversions of media_probe.rs keep their own limit; only checked formats are opened (`-format_whitelist`). Where the titles are Node's, a file whose keyframes are not stored yet is Node's too | local_hls.rs, ffmpeg_slots.rs |
| Subtitles: tracks inside films (ffprobe and ffmpeg, which only ever get an address of this server), searches at the three sites and Jellyfin, files, the ones kept on. `RUST_LEAVE=subtitles` | subtitles.rs, media_probe.rs, subtitle_search.rs, subtitle_choices.rs, subtitle_text.rs (Node: src/infra/frontKeys.ts hands over the built-in key) |
| Sign-up, forgotten and new password, the first set-up, the admin password sign-in, and all mail: our own SMTP client, no crate. Node asks for the letters it needs (`POST /mail/send`) and hears of the setting the set-up saves (`POST /__front/setting-saved`). `RUST_LEAVE=accounts` leaves all of it to Node | accounts_write.rs, mail.rs (Node: src/auth/email.ts) |
| Admin › Settings (every setting, the test mail), the jobs of both programs, the set-up guide, Admin › Security. A saved setting counts in both programs before the answer goes out (`POST /__front/setting-saved`); Node lists and starts its own jobs when asked (`/__front/jobs-list`, `/__front/jobs-run`). `RUST_LEAVE=settings`, or a variable the page shows that is only in Node's `.env` file, leaves it to Node | admin_desk.rs (which area is on, what follows an answer), admin.rs, admin_settings.rs, setting_list.in (the list of settings), admin_security.rs |
| Admin › Users. A deleted account's history leaves everybody's Home at once, in both programs (`POST /__front/viewer-changed`). Switched off, deleted or with a new password from an admin, an account also loses its stream links and what is open on them, whichever program sends it (stream_tokens.rs `end_viewer`, open_streams.rs; Node: src/services/viewerStreams.ts, `POST /__front/viewer-ended`, `/tokens/end`). `RUST_LEAVE=users` | admin_users.rs |
| Admin › Content manager: names, hiding, moves and places of titles and categories. After a change Node drops its copies before the answer goes out (`POST /__front/overrides-changed`). `RUST_LEAVE=content` | admin_content.rs, override_store.rs |
| Admin › IPTV: the profiles, which one is active, the active one's configuration, clearing its lists, title words. On only where Rust keeps the provider's lists (`PORTALCAST_LISTS=rust`) and the live connection; else all of it is Node's. Rust takes the provider itself, then Node reads the profile again and drops its copies (`POST /__front/profile-changed {missing}`), then the apps hear `config_changed`. `RUST_LEAVE=profiles` | admin_profiles.rs, profile_secrets.rs (what is hidden in an answer, and the stored form), title_words.rs (Node: src/infra/profileCalls.ts) |
| Broken streams: every stream that played or failed, hiding a film the provider says is gone, Admin's list with its test. One writer: on where the provider is Rust's (`PORTALCAST_PROVIDER` and `PORTALCAST_M3U`), and Node then passes on what its own streams did (`POST /failures/told`) and writes none; it hears of a film hidden or shown (`POST /__front/overrides-changed`). A row with an odd value: Node answers. `RUST_LEAVE=failures` | failure_rows.rs, stream_failures.rs, stream_events.rs (Node: src/services/StreamFailures.ts) |
| What only the owner can do (the subscription's end 14, 3 and 0 days before, an account or a key that is refused, a provider away, a full or read-only disk, failing backups, a damaged database, too little memory): `needs.notices` in the overview, and one mail for each. On whenever the front door runs, whoever answers Admin: Node's overview asks for them (`GET /notices`) and Node tells what only it knows (`POST /notices/told`). Pictures give way when their disk is nearly full | notices.rs (looks every 10 minutes; Node: src/services/ownerNotices.ts), owner_notices.rs (what is said and when it is mailed), provider_standing.rs, disk.rs, refused_keys.rs |
| Admin's figures: who watches, requests to the outside, the portal's health, the overview, accounts in numbers, and Rust's own lines on the log page. Wired in and **off** unless `PORTALCAST_FIGURES=rust`, which needs `PORTALCAST_PROVIDER`, `PORTALCAST_M3U` and the live connection in Rust (log line `figures_left_to_node`). Node then tells what it streams and asks itself, and asks here for the portal's health. `RUST_LEAVE=figures` | admin_overview.rs, watching.rs, portal_figures.rs, portal_health.rs, log.rs (Node: src/services/figuresFromRust.ts) |
| Counting: per route, how often Rust answered and how fast, and why it left the rest to Node; one `routes` log line an hour | left_to_node.rs |
| hapi's answer envelope, and Node's GET caching (ETag, max-age, 304) | api.rs |

**Routes Rust answers** (front.rs ANSWERED, ANSWERED_GET, ANSWERED_OPEN_GET, CACHED):

- POST /api/auth/: refresh, logout, login, google, jellyfin, device/code, device/poll, device/authorize; signup, forgot-password, reset-password, setup, admin (accounts_write.rs ROUTES)
- GET /api/user/profile
- /api/admin/: settings, jobs, setup-guide, security, users, genres, items; title-words where Rust keeps the lists; stream-failures where the provider is Rust's; with the figures on: overview, streams, portal-metrics, stats (admin.rs ROUTES)
- /api/profiles, /api/config, POST /api/clear-cache, where Rust keeps the lists (admin.rs ROUTES)
- OPTIONS under /api/ (a browser that asks first); without Node also a stream link nobody made, and /api/health
- GET /api/auth/: google/client-id, jellyfin/enabled, setup/status
- GET /api/v2/movie-groups, /api/v2/series-groups, /api/v2/groups (cached 600 s; none yet: 302 to the refresh)
- GET /api/v2/discover/: facets, browse, rows, similar, variants, recommendations; /api/v2/people, /people/{id}, /search/people
- PUT and DELETE /api/user/progress, /watched, /hidden; GET /api/user/hidden; PUT /api/user/preferences; POST /api/user/clear-history (Node: sports leagues lists)
- GET /api/v2/sports, /api/v2/sports/leagues
- GET /api/v2/refresh-groups, refresh-channels, refresh-movie-groups, refresh-series-groups, when Rust keeps the lists
- GET /api/v2/epg, /api/v2/epg/window (a Range request: Node; without Node such a request for any page gets the whole)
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

**Next: lower Node's memory** (owner, 2026-12-14). What Node held after start, measured on a copy of the live
database (2026-12-14, a script, no server; not re-checked since the settings below):

| | RSS |
|---|---|
| Node, its modules, the database and settings | ~140 MB |
| The catalog snapshot (one buffer: text pool 118 MB, columns ~95 MB) | +213 MB |
| Building the Discover index (heap +11 MB, the rest SQLite's cache and the build's native memory) | +112 MB |
| SQLite's memory-mapped database file (256 MB per connection; file pages, given back under pressure) | +~150 MB |

Built, all behind settings (group Catalog) that keep today's behaviour unless noted: Rust reads the snapshot file in
three tiers and answers the catalog, Discover, Home, people and viewer routes; `catalogBuild` (`worker`, `process`,
`rust`), `catalogHold` and `discoverHold` (`onDemand` by default behind the front door); the
`routes` counts that show what Rust leaves to Node. How they work: `skill-catalog-snapshot.md`.

Open:

1. **The defaults, watched.** `catalogHold` = `onDemand` and `catalogBuild` = `rust` are the defaults since 2026-12-23. Over 7 days with a provider update, a restart and a day of enrichment: the `routes` reasons `list_changed`, `online_expired` and `not_ready` at 0, every other heavy reason under 10 a day; Node's memory from the log lines `[memory] after the start` and `[BackgroundJobService]`.
2. **The Rust build** (`catalogBuild` = `rust`): compare its file with Node's on a full copy of the data and measure its peak (estimate under 100 MB; Node's build was 433 MB and 36 s on 132,000 titles).
3. **Smaller Node caches:** a setting for SQLite's `mmap_size` (256 MB today, `src/db/index.ts`) and a smaller portal text cache. Not built; done when play link, guide and admin p95 are not slower beyond noise.
4. **Checks not yet run for real:** memory comes back after loading and dropping the snapshot and the index 20 times in the Alpine image; profile switch plus an accented search plus a build at once in a 1 GB container; a provider update on a copy while paging "All Movies"; a restart under load; a truncated catalog file (one rebuild, no loop); the Rust child killed half-way (no half file under the real name).
5. **A title's category**, settled: with `catalogHold` = `onDemand` it is the row's in `content_meta`, as `title_open.rs` and `play_link.rs` take it whatever the setting; with the snapshot held Node takes the first in genre order. Both hold the title. None of 131,902 titles of a copy is in two categories.
6. **Phase 4's remaining reads and the later phases:** the `/api/user` reads that need a Node fix first (`hidden` is cached and a profile save does not clear it; `opensubtitles` needs the built-in key), settings writes with Admin > Settings, users, profiles and user management, the routes that write watch history (Node keeps viewers in memory), then Phases 5 to 7.
