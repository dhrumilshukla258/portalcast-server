# Node without the catalog in memory: plan

Status (2026-12-22): design only, nothing built. It details item 4 under "Next" in `rust-server-plan.md`.
Written from the code at bd9c4c2 plus the uncommitted Home work. Nothing was run for it.
"Measured" numbers come from `rust-server-plan.md`, `skill-catalog-snapshot.md` and the history. The rest is marked "est.".

**Goal:** Rust answers catalog requests. Node stops holding the snapshot, the Discover index and the people index.
Node can still answer every request correctly, only slower. **Non-goals:** new answers, deleting Node's code.

## 1. What must be fixed first (found while reading)

1. **Rust switches itself off when Node holds no snapshot.** `catalogAnswerVersion()` is null without
   `catalogSnapshot()` (answerVersion.ts:42). Rust then closes its catalog and Discover (front.rs:336-347), so every
   request goes to Node. The version must depend on "a usable file exists", not on `current`.
2. **The poll would rebuild every 10 minutes for ever.** `poll()` stops only when `current` is up to date
   (store.ts:227). `rebuildCatalogSoon()` does nothing without `current` (store.ts:217), so a profile switch would
   never rebuild. Both must compare with a kept version.
3. **"All Movies" leaves Rust after every provider update.** One visible list that differs from the snapshot makes the
   whole page None (catalog_all.rs:271). It lasts until the rebuild: 60 s to 10 min, plus the build. Not rare.
4. **Home leaves Rust when an online list expires.** Trending is kept 6 h, TMDB lists 12 h, Netflix 24 h (home.rs
   header). Only a Home build in Node fetches them (homeOnline.ts header), and that build needs the index and facts.
5. **People search in Node answers "nobody" when it has no index** (peopleSearch.ts:611-614), with `ready:false`. The
   route is in the caching rules (httpCaching.ts:33), so at the current `v` that empty answer is kept for a year.
6. **Existing bug, both servers:** people search reads the snapshot file, but its answer is pinned to the change-log
   version (discover_route.rs:495-501, 561; httpCaching.ts:77). A person changed after the build is answered old
   and kept for a year. The rebuild does not move the version, so it stays until some other change does.

## 2. Who still reads what in Node

Cost "from the database" is per call. "Rust" means Rust answers it and Node sees only what Rust leaves.

### (a) The snapshot

| Reader | Where | How often | From the database alone |
|---|---|---|---|
| "All" pages and search | all.ts:38 (movies.ts:300, series.ts:232) | Rust; left: finding 3, non-ASCII or long search, any search with local titles, an item moved into "*" | The union: about +200 MB heap, never dropped, seconds to build |
| Opening a movie with `category=*` | all.ts:55 (movies.ts:198) | Every such open that names no category; Rust never takes it | Title row by id, then one list: ms |
| Play link's name, category, "can be hidden" | all.ts:62 (movies.ts:516, 611) | Only clients that omit title, category or itemId (ours send them) | Same as above |
| Cards, details, versions, cast, a person's titles | cards.ts:90, 153, 188, 220, 255 | Rust; Node for leftovers, `PUT /api/user/watched` (user.ts:70), Home | Already written, equal. Browse median 7.9 -> 15.1 ms, details 1.95 -> 6.9 ms, person p95 16 -> 44 ms (measured) |
| People search and People tab | peopleSearch.ts:561-571 | Rust; left: non-ASCII | Own worker build: 4-6 s scan, about 20 MB |
| Shadow check | shadow.ts:32 | 1 in 20 snapshot answers | Not needed when answers come from the database |
| Admin Overview | overview.ts:89 | Per open | Version and size from the kept header |
| Answer version | answerVersion.ts:42 | Every /api answer and the 1 s stamp | A kept flag |

Opening a series already uses the lists, not the snapshot (series.ts:116-126). Sockets read none of these.

### (b) The Discover index

| Reader | Where | How often | From the database alone |
|---|---|---|---|
| Start-up | server.ts:423; Home facts at 45 s, server.ts:451 | Every start | Not needed once Rust answers |
| Rebuild 2 s after each cache clear | discoverIndex.ts:78-87 | Enrichment, edits, library scans, stream auto-hide | Not needed |
| Facets, browse, rows, similar, recommendations | discover/index.ts:333, 391, 426, 459, 694 | Rust; leftovers | Bad: facets about 4.1 s, browse 0.6-3.9 s (measured) |
| Home and its facts | home.ts:244, homeThemes.ts:86 | Rust; finding 4 | Needs the index; facts about 4 s more |
| Content manager's title counts | contentmanager/genres.ts:30 | Per open; shows 0 when the index is absent | One GROUP BY over the table: est. 1-4 s cold |

### (c) The people index

Besides (a): `buildPeopleIndex` 30 s after start (server.ts:449), `markPeopleChanged` (peopleSearch.ts:598), and
`loadGenders` after each gender fill that stored something, up to every 10 min (peopleGender.ts:52). That last one
reads every credit's role for a People tab Rust now answers. Skip it unless Node's People tab was used recently.

### (d) Parsed lists

| Reader | Where | How often | Note |
|---|---|---|---|
| Raw text cache | xtreamCache.ts:49-50 | Always | Up to 32 M characters (32-64 MB), 30 min |
| Prepared category lists | categoryLists.ts | Categories Rust leaves (expired, changed) | Up to 24 parsed lists; the 10 min limit is only checked when read |
| Search indexes | searchIndex.ts:192-193 | Search inside one category | Up to 64, holding their items, never expire |
| Warm, sweep | server.ts:472, 501; metaEnrichment.ts:755 | Start and daily | One category at a time |
| Enrichment | metaEnrichment.ts:386, 432 | Start and daily | One category at a time |
| Provider dates, new episodes | providerDates.ts:46, episodeWatch.ts:109 | Every 6 h | One at a time; dates keep a 132k-entry map while running |
| One-time fix-ups | metaEnrichment.ts:907, 1062 | Once per database | Hold every item or plot at once |
| Content manager's item counts | genres.ts:32-36 | Per open | Reads every list in parallel: est. 100-200 MB for a moment, today too |

The jobs need the lists, not the snapshot. They already read the database, so they can stay as they are.

## 3. Building the snapshot without Node holding it

**Now:** a worker thread packs the sections, hands them to the main thread, which keeps them and writes the file
(store.ts:173-200). Peak is +334 to +382 MB inside Node (measured), with the old snapshot still held.

**Proposed: a child process, not a worker.** The builder is already one self-contained piece of source that needs only
sqlite3 and zlib (builder.ts, `buildSnapshot`). Run it as `node -`, the script on stdin (Windows limits a command line's
length). It writes the `.tmp` file, renames it, prints `{version, builtAt, counts, checksum, stages}` and exits.
- All its memory goes back to the system on exit. A worker's freed memory may stay with the process.
- It can be stopped safely. A worker holding sqlite3 cannot: that aborts the server (builder.ts header).
- On Linux it raises its own `oom_score_adj`, so if memory runs out the build dies, not the server.
- Set its `NODE_OPTIONS` explicitly; do not inherit the server's.
- Node keeps only `{version, builtAt, file, counts, size}`.

**Peak then:** Node unchanged, plus a child of est. 380-430 MB for the build (about 22 s on the working copy). Old and
new snapshot are never held together.

**Later, in Rust.** It is possible: Rust reads this format and has the normalizer. Texts can go straight to the file and
be compared on disk when hashes match. Est. peak 100-150 MB. This needs the pool sections listed first in the header;
both readers hash in header order, so the format allows it. Proof: the same checksum as Node's file, section by section.

**What else depends on `current`:**

| | Needs |
|---|---|
| Answer versions | Finding 1. `knownCatalogChange` stays: the 5 s poll keeps it. |
| `catalogStatus` (store.ts:148) | Nothing calls it. Remove it, or make it Admin's source. |
| `listMatchesSnapshot` | Only views.ts:75. On a load on demand, make the versions again as `loadOrBuild` does (store.ts:259-262). |
| `pruneChanges` (store.ts:202) | Prune only after the rename, and only rows with `seq <=` the version Rust says it holds. Else a Rust still on an old file misses a pruned change and serves old lists as current. |
| File check at start | Today Node checks the checksum. Then Node reads only the header, and Rust (which checks on open) reports what it holds: `GET /catalog/held` on the control socket. "Unusable" makes Node rebuild once. |

## 4. When a request does reach Node

Container limit 1,024 MB; the example compose sets a 768 MB heap. Mapped database pages (about 150 MB) count in RSS but
the system can take them back, so they do not cause an out-of-memory kill on their own.

| Path left to Node | Time | Memory | Could it break 1 GB? |
|---|---|---|---|
| "All" through the union | est. 2-5 s first | about +200 MB heap, kept for ever | With a build at the same time: about 980 MB, yes |
| "All" through the snapshot, loaded on demand | 0.6-0.9 s (measured load) | +213 MB, one buffer, freed when dropped | Alone no; with a build yes |
| Discover index | about 1 s | +112 MB at build; only about 11 MB of it is the index | No; the rest may not be given back |
| Home facts | about 4 s | not measured, est. 30-60 MB | No |
| Cards, details, cast | ms | none | No |

The worst case is a profile switch: Node would load the old snapshot, parse the new profile's lists beside it
(views.ts `changed`, kept until the rebuild), and build. That is over 1 GB today as well (est.).

**One guard per reader:**

| Reader | Pick |
|---|---|
| "All" pages and search | Snapshot loaded on demand (one shared load), dropped after 5 min idle. Same code as today, so the same answers. Never the union. |
| Category of a title, play link item | The database: `content_meta.portalCategoryId`, checked against that one list and the hidden categories, else the existing scan. |
| Cards, details, versions, cast, person | The database: `source()` (cards.ts:28) returns null. |
| People search and tab | The same on-demand snapshot. Wait for it, never answer empty. `ready:false` answers get `no-store`. |
| Discover index, Home facts | Built on demand, dropped together after 10 min idle. A cache clear drops them and does not rebuild. Read the big queries in pages, as homeThemes.ts `metaPages` does. |
| Content manager counts | One GROUP BY, kept until the catalog version moves; list lengths read one after another. |
| Parsed lists | Text cache 8 M characters; prepared lists and search indexes dropped by a timer after 10 min. |

**One big thing at a time.** A single lock covers build, snapshot load and index build. A build first drops an on-demand
snapshot. A request that needs the snapshot during a routine build stops that build (once; the next one runs through)
and it starts again later. During a first build or a profile switch the request waits, as it waits for start-up now.

**Not picked:** reading the file section by section in Node, as Rust does. Est. 35 MB instead of 213 for "All", but a
broad search would do many small blocking reads on Node's only thread. Reconsider if the counters show frequent loads.

## 5. Counting what Rust leaves to Node

The access log cannot tell: Rust's lines are written into Node's log in the same form (access_log.rs).

- **Where:** front.rs `forward`. An owned path refused by `answers_here` (line 825), or None from `answer_here` (line 708).
- **What:** two counters per route, `answered` and `left`, and `left` split by a fixed list of reasons: `shape`,
  `not_ready`, `list_changed`, `local_titles`, `non_ascii`, `moved_in`, `index_missing`, `title_words`,
  `online_expired`, `expired_list`, `kept_answer`, `odd_value`. Modules set the reason where they return None today.
- Fixed names only, so a client cannot grow it. Never the query text: searches are private.
- **Out:** `GET /routes/left` on the control socket; one log line an hour and at stop,
  `{"event":"left_to_node","hours":1,"routes":{"movies *":{"answered":812,"left":3,"why":{"non_ascii":3}}}}`;
  a row in Admin › Overview, "Left to Node today".
- **To Node:** header `x-portalcast-left: <reason>`, stripped from clients like the other front headers (front.rs:522-526).
- **In Node:** count each entry to `view()`, `source()`, `getDiscoverIndex()`, `activeIndex()` by request or background,
  and log every heavy load with its reason, time and RSS before and after. This also catches jobs, which Rust cannot see.
- **Ready to switch:** 7 days that include a provider update, a restart and a day of enrichment, with
  `list_changed`, `online_expired` and `not_ready` at 0 and all other heavy reasons under 10 a day.

## 6. Steps

New settings go in group Catalog and default to today's behaviour. The "on demand" ones work only behind the front door
(`behindFrontDoor`). Installs with `TLS_CERT_PATH`, the native packages and `npm start` have no Rust in front
(front.rs:376, launcher.js:182), so they keep the snapshot.
RSS is Node's, steady, from 709 MB (measured). Later rows are subtraction from measured parts, so est. ±40 MB.

| # | Step | Setting | Done when | Node RSS |
|---|---|---|---|---|
| 1 | Counters (section 5). Fix finding 6: people answers are kept a year only when no person or credit changed since the file | none | A week of numbers | 709 |
| 2 | Close the frequent gaps. Rust reads a changed list from the database. Node refreshes the online lists on a timer before they expire, and Rust names a viewer's missing country. Rust holds owned requests up to 15 s at start until its file and index are ready | none | The three "must be 0" reasons are 0 | 709 |
| 3 | Build in a child process; a kept version beside `current` (findings 1 and 2); prune rule; `/catalog/held` | `catalogBuild` = worker / process | 20 builds; sections equal to the worker's; Node's RSS flat during a build | 709 (peak -334 to -382, moved to the child) |
| 4 | Node does not hold the snapshot: database for cards and lookups, on-demand load for "All" and people, the lock | `catalogHold` = always / onDemand | 7 days: no wrong answer, no restart, under 10 loads a day | about 495 |
| 5 | Index, facts and gender columns on demand; no priming at start; counts by query | `discoverHold` = always / onDemand | 7 days; index builds under 5 a day | about 385-430 |
| 6 | Smaller caches: `mmap_size` 0 and the text cache at 8 M characters in Node | `nodeDatabaseMapMb` = 256 / 0 | Play link, guide and admin p95 not slower beyond noise | about 230-260 |
| 7 | The build in Rust | `catalogBuild` = rust | Checksum equal on three databases | Same; build peak est. 100-150 MB in Rust |

After step 7 the catalog costs about 6 MB (front, measured 5.9 before Discover) plus Rust's index, people columns and
block cache: est. 25-35 MB, under the 99 MB goal. Only step 7 brings the build itself near that goal.

**Measure at each step:** `RssAnon`, RSS, heap and buffers (memory.ts), and the container's anon and file memory, at
10 min, 1 h and 24 h after start and during a build; p50/p95 of the owned routes; time and count of heavy loads.

**Rollback:** set the setting back. Steps 4 and 5 apply without a restart: "always" loads again at once. Step 3 falls
back to the worker by itself after two failed child builds. Steps 1 and 2 roll back with the image.
Do steps 4, 5 and 6 in separate releases, so each number has one cause.

**What could make answers differ or a year-cached answer go stale:**
- The version must never exist without a usable file, and must never go down within one start.
- Node's own version counters for lists start again at each load; the change log has to fill the gap (store.ts:259-262).
- An index dropped by a cache clear must not be served by a build that started before it (the `generation` check,
  discoverIndex.ts:119-124, stays).
- An answer made while something is loading, or marked `ready:false`, must never be pinned.
- A title's category from `content_meta` can differ from "first in genre order" when a title is in two categories.
  Check on a copy of the data: every movie, both ways, and list the differences before switching.
- A profile switch: the file belongs to the old profile until the rebuild. Same version, same name, other content;
  Rust notices by time and size (catalog_route.rs `newest_file`).

## 7. Test these first

1. **Finding 1, for real:** `current` null and a good file. Does the stamp still carry a version, and does Rust stay open?
2. **Memory really comes back.** Load and drop the snapshot 20 times, then the index 20 times, in the Alpine image. If the
   index's 100 MB stays after a drop, build it in a child too or make sure nothing asks for it.
3. **The worst moment:** profile switch, search with an accent and a build at once, in a 1 GB container.
4. **A provider update on a copy:** change one list, then page "All Movies" until the rebuild. Every page from Rust and
   equal to Node's.
5. **A restart under load:** no request reaches the index or the snapshot in Node in the first minute.
6. **A broken file:** truncate it. Rust refuses it, Node hears, one rebuild follows, not a loop.
7. **The child being killed** half-way: no half file under the real name, old answers continue, the `.tmp` is removed.
