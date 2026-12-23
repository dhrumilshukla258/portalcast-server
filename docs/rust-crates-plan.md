# Plan: the Rust server in crates

Steps 0 to 6 are written: the workspace, `base`, `net`, `media`, `accounts`, `titles`, and `catalog` with `discover` and `tv` (the second half of `titles`, and step 6, not compiled yet). Goal: a change compiles and tests only its own part. While all of it was one crate, every change
compiled 108,000 lines, tests included. Not a goal: other behaviour, a faster server, a crate for others to use.

## Before the split, measured (2026-12-22, kiln job 2146, warm target folder)

Layout 1 s, Clippy 19 s, compile 33 s, unit tests 33 s (618), end-to-end tests 13 s: about 100 s. Over 27 earlier jobs on the
same machine the compile time followed the size of the code: about 0.3 s for each 1,000 lines; Clippy about 0.18 s.
`rust-check.mjs` leaves out tests whose code did not change (about 8 of the 33 s stay at the median); it cannot make the compiler do less.

## The crates

Sizes are the lines of the `.rs` files with their tests, counted 2026-12-22 (after step 6); the crates not made yet show what their modules hold today. Each uses only what stands in "uses" (and what that uses). `node scripts/rust-areas.mjs` reads the same
dependencies; this split was checked against them, and what points the wrong way is listed under "What has to move".

| Crate (`rust/crates/…`) | Lines | Modules | Uses |
|---|---|---|---|
| `base` | 10,956 | time, kind, search_fold, local_time, js_json, js_math, catalog_build_json, provider_json, provider_ids, settings, crypto, secret, sealed_cmd, md5, password, db, schema, backup, integrity, env_file, body, web_app, access_log, client_ip, private_address, hygiene, sniff_image, left_to_node, channel_order, home_names, language_names, js_number, query, log, setting_list, title_clean | – |
| `net` | 13,726 | http_out, list_store, list_source, provider_door, upstream, tmdb_http, api, hapi_bytes, outcome, small_facts, home_version, watching, security, route_gate, engine_polling, stream_tokens, stream_events, stream_playlist, stream_relay, viewer | base |
| `accounts` | 9,765 | auth, account, accounts_write, mail, google, jellyfin, sign_in_page, viewer_writes, media_info, live_connection | net |
| `titles` | 23,520 | match_rules, imdb_match, imdb_build, tmdb_meta, title_people, catalog_build, catalog_build_store, library_names, library_nfo, enrich_run, enrich_sources, enrich_fixups, title_store, match_fix, people_jobs | base, net (with `list_store`, `list_source`, `provider_door`) |
| `catalog` | 10,442 | catalog_all, catalog_category, catalog_changed, catalog_file, catalog_groups, catalog_page, catalog_route, catalog_search, answer_version, cards, local_art, local_titles, episode_info, season_merge, title_details, progress | base, net |
| `discover` | 9,571 | discover_index, discover_route, person, people_search, similar, home, home_facts, home_themes, online_lists | catalog, base, net |
| `tv` | 6,444 | guide, channel_list, sports, sports_fetch, sports_leagues, sports_match, sports_skip | catalog, base, net |
| `provider` | 13,930 | provider_brake, counts, downloads, http, m3u, m3u_parse, pace, profile, side, stalker, values, wire, xmltv, xtream | base, net |
| `lists` | 8,027 | list_catchup, list_day, list_routes, list_side, list_warm, provider_lists, guide_download | provider, net, base |
| `library` | 5,553 | library_scan, library_probe, jellyfin_sync | titles, media, net, base |
| `admin` | 16,780 | admin, admin_content, admin_titles, admin_settings, admin_profiles, admin_libraries, admin_users, admin_overview, admin_security, profile_secrets, custom_art, portal_figures, portal_health, multipart, title_words, failure_rows, channel_logos, stream_failures | every other crate (with `upkeep` for jobs, poster_prefill, catalog_keeper) |
| `media` | 19,286 | image_*, local_files, local_images, jellyfin_relay, media_probe, subtitle*, live, live_portal, live_channel, live_segments | net |
| `play` | 3,783 | title_open, play_link, downloads | catalog, media, provider, net, base |
| `upkeep` | 5,002 | catalog_keeper, catalog_triggers, cleanup, poster_prefill, storage_steps, jobs | catalog, titles, media, net, base |
| `portalcast` (the program, `rust/src`) | 11,700 | front, control, launch, small_routes, admin_desk, start_up, alone, title_side: what joins two crates | all |

`accounts`, `titles`, `provider` and `media` do not know each other; `library` (over titles and media) and `lists` (over provider) sit beside them. What joins two of them stays in the program (`title_side`, `admin_desk`). `catalog` was the largest part; it is now three crates: `discover` and `tv` use `catalog`, not each other.

What tests of several areas share, and where `rust/tests/cases` lies, is `portalcast_base::testing`; stand-ins for providers and sites are `portalcast_net::testing`. They exist only with the
feature `testing`, which each crate asks for in its `[dev-dependencies]`. Test-only functions that other crates' tests need are
marked `#[cfg(any(test, feature = "testing"))]`. The daily check builds with that feature on, so a use of such a function in the
program itself is found only by a build without tests (`rust-release`, `both`).

## What has to move

| What | To | Why |
|---|---|---|
| `log` with Admin's list of lines (done; `front::log` passes it on) | base | 33 modules use it and nothing else of the front door; it is what ties nearly everything into one knot |
| the list of settings (admin_settings) | `base::setting_list` (done) | the settings and their page read the same list |
| `Outcome` with its `Event`, `reply`, `truthy`, `random_uuid`, `public_origin` (auth), `base_url` (jellyfin) | `net::outcome` (done; `auth` and `jellyfin` pass them on) | every area answers with them |
| `home_version` with `Written` (viewer_writes); `Facts` (small_routes) with `ServerKeys` (subtitle_accounts) | `net::home_version`, `net::small_facts` (done) | the answer stamp holds them |
| `active_profile` (catalog_groups), `decoded` (catalog_route), `values` (play_link), `js_number` (catalog_page), `number_of` (episode_info), the table of language names | `base::db`, `query`, `js_number`, `language_names` (done) | small helpers that other crates borrow |
| `origin` (catalog_route), `viewer_label` (channel_list) | `net::outcome` (done) | the same |
| `Kind` (catalog_page), `normalize` with its table (catalog_search), `json_str` (catalog_page) | `base::kind`, `base::search_fold`, `base::js_json` (done; the old places pass them on) | `titles` needs them |
| `strip_id` (catalog_groups), `of_other_profile` (season_merge) | base, when `provider` is made | `titles` does not use them |
| `list_store`, `list_source` (without `ProviderLists`, now `provider_lists` in the program), `provider_door` | `net` (done) | `titles` reads the provider's lists through them, `provider` writes them |
| the helpers of `enrich_fixups::tests` (`Stand`, `database`, `title`, `run`, `film`, `away`) | `titles::testing` (done) | tests of Admin and the channel logos in the program use them |
| the replay of the library's pure cases (`library_names::tests::recorded`) | `titles::testing::recorded` (done) | `library_probe`, which stays in the program, replays them too |
| `LocalPlay` (play_link) | `media::local_files` (done) | it makes the link |
| `PortalCalls` (live_portal) | stays in media | its other user, title_open, is in the program |
| help inside `catalog_route::tests`, `subtitles::tests`, `image_cache::tests` | `base::testing`, `net::testing`, `media::testing` (done) | other areas' tests use it |
| what the replay of local_files read with play_link | a test of play_link that compares the two readings (done) | it joined two crates |
| `alone::is_on` (the one switch `PORTALCAST_ALONE` that `catalog_route` reads; `alone` passes it on) | `base::rust_switch` (theirs; `alone` passes it on) (done) | the catalog must not use the program's `alone` |
| `Clock` and `allowed` (online_lists; `online_lists` passes them on) | `net::upstream` (done) | `sports_fetch` (tv) used them, and tv must not use discover |
| `crate::front::log` in `guide`, `online_lists`, `sports_fetch` | `crate::log::log` (done) | the one place the front door was named; it is the same function |
| `use crate::auth::{Outcome, reply}` in catalog and discover files | `crate::outcome::{Outcome, reply}` (done) | `auth` is `accounts`; `auth` only passed them on |
| the replay of Home, Discover and the catalog's routes together (`local_titles::tests::Recorded`, 2 tests) | `discover/src/local_titles_tests.rs` (done) | it joins `catalog_route` and `discover_route`: the one place a catalog test used Discover |
| `catalog_route::tests::{fill, difference, install}` | a `pub mod tests` of `catalog_route` behind `testing` (done; the real tests are `mod checks`) | 20 modules of the program, discover and tv name the path |

## What a change costs afterwards

Estimated, not measured: the lines of the changed crate and of those that use it, one after the other, times the figures
above, plus 3 s to link; tests by their share; 1 s layout and 13 s end-to-end tests included.

| Changed | Lines compiled | Compile | Clippy | Whole round |
|---|---|---|---|---|
| nothing split: today, with changed tests only | 108,000 | 33 s | 19 s | 75 s |
| program | 11,000 | 6 s | 2 s | 25 s |
| accounts | 20,000 | 9 s | 4 s | 30 s |
| media or provider | 27,000 to 29,000 | 12 s | 5 s | 35 s |
| catalog | 31,000 (10,400 + 9,600 + 11,000) | 12 s | 6 s | 38 s |
| discover | 20,600 | 8 s | 4 s | 30 s |
| tv | 17,400 | 7 s | 3 s | 28 s |
| titles | 49,000 | 18 s | 9 s | 45 s |
| net or base | 102,000 to 110,000, of them 58,000 to 66,000 one after the other | 20 to 33 s | 11 to 19 s | 50 to 75 s |

Checked against the 135 commits since 2026-12-15 (before step 6): the median commit would compile 37,000 lines, a quarter at most 29,000. 55
of them (41 %) touched `base` or `net` and would gain little. So a type or helper goes down there only when two crates need
it, and what still changes often stays above.

The end-to-end tests are cut by area (`rust/tests/front/`), so a small change runs only those that reach it.

## Order

Each step is one commit, moves files with `git mv`, changes no behaviour, and is not mixed with other work.

0. **Tools** (done). The root `Cargo.toml` is the workspace too; versions and lints stand there once. `rust-check.mjs` checks and
   tests every crate, `rust-areas.mjs` reads every crate.
1. **`base`** (done).
2. **`net`** (done), with the small types above.
3. **`media`** (done), then **`accounts`** (done).
4. **`provider`**, once `list_*` and `guide_download` are merged and used.
5. **`titles`** (written 2026-12-22, the second half not compiled yet).
10. **`play`, `upkeep`** (written 2026-12-22, not compiled yet): `title_open`, `play_link`, `downloads`; the keeper, clean-up, storage steps, poster prefill. `launch` and `control` stay: `launch` prints the program's `VERSION`, `control` holds `TitleSide`, `Jobs` and `FiguresHere`.
6. **`catalog`, `discover`, `tv`** (written 2026-12-22, not compiled yet): one step, three crates; every `pub(crate)` of `catalog` is `pub`, as
   `discover`, `tv` and the program name them. `discover` and `tv` have none that leaves them. The files of `guide`, `sports*` and `channel_list` changed
   only in paths (`include_str!`, `front::log`, `Clock`, `allowed`), for another branch is working on them.

Measure after step 1 and after step 3. Stop there if a change in `media` does not come under 45 s.

**Work in progress is not disturbed**, because a moved module keeps its name: the crate it left has
`pub(crate) use portalcast_base::{time, settings};` in its root, so `crate::time::now_ms()` still compiles everywhere,
also in branches not merged yet. Only the moved file changes: `pub(crate)` becomes `pub`, and its cases are found through
`testing::cases()`. A file with unmerged work is not moved; its lane is asked first.

**New pieces start in the right place:** once a crate exists, a new module goes to `rust/crates/<crate>/src/` with its `mod`
line in that crate's `lib.rs`. Before that it goes to `rust/src` as now, uses nothing of `front` but `log`, and only what its
future crate may use (table above). A lane's order names the crate. Lanes then share `main.rs` less: 41 of the 135 commits touched it.

## The shipped program

Fat LTO with one codegen unit joins all crates into one before it optimises, so splitting takes nothing away from it: profile,
target and panic stay as they are, in the root `Cargo.toml` (the only place Cargo reads profiles from). Expected: the same
speed, size within 1 %, build time about the same, as nearly all of it is that joint step. The Dockerfile copies `rust/`
whole, so it needs no change; `.github/workflows/docker.yml` reads the film formats from `rust/crates/media/src/media_probe.rs`.

Not proven until measured: after steps 1, 3 and 5 compare `rust-release` (seconds, bytes) and the `measure` platform with step 0.
More than 1 % in size or beyond noise in time is explained or taken back before the next step.

## What it costs

- The compiler no longer reports an unused `pub` function of a library crate. Keep `pub(crate)` for all that does not leave its crate.
- Each crate has a test program with SQLite linked in: more disk on the build machine, written only for crates that were compiled.
- Way back: each step is one commit of moves; reverting it restores the files.
