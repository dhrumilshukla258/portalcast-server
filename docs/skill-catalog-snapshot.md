# Catalog snapshot

The whole catalog packed in memory as typed arrays, so pages are answered without the database. Code: `src/content/catalog/`. Setting `catalogSnapshot` (group Catalog, default off, applies on restart).

Who reads it. Node's own readers (the "All" view, Discover's cards, details, versions, cast, person titles, people search) use it while the setting is on; with the setting off they use the database and `catalogUnion`. Behind the Rust front door Rust reads the same file (`rust/crates/catalog/src/catalog_file.rs` and the readers listed under "Where it stands" in `docs/rust-server-plan.md`), so Node only builds it and answers what Rust leaves to it. Discover's index and the Home facts are separate structures ([[skill-discover]], [[skill-home-rows]]).

## Files

| File | Owns |
| --- | --- |
| `builder.ts` | `buildSnapshot()`: reads the database in a worker thread, returns the sections |
| `snapshot.ts` | `CatalogSnapshot`: the only reader. Routes call its methods, never index sections themselves |
| `format.ts` | The snapshot file: write, read and verify |
| `changes.ts` | Change capture: triggers that log changed keys to `catalog_changes` |
| `store.ts` | Load at start, rebuild after changes, status for admin; which cache version of each list the snapshot holds |
| `views.ts` | The "All" view: browse with overrides, search, id lookups, changed lists |
| `cards.ts` | Discover's title data: card rows and tags, a title's group, the versions list, cast and crew; anything changed since the build is read from the database |
| `shadow.ts` | The shadow check of Discover answers against the database |
| `all.ts` | What the routes call for "All": the view when the setting is on, `catalogUnion` when off (the one place that chooses) |

## What is in it

One row per `content_meta` row ("copy"), person, credit and IPTV list entry, as columns:

- **Text** is stored once in a pool (8 MB chunks) and referenced by a 32-bit id. The same plot on three IPTV copies, a poster path, a role name: one copy each. 2.7 million distinct texts on the working copy.
- **Numbers**: whole-number columns are `Int32Array` (NULL = `INT_NULL`) or `Int16Array` when every value fits; others `Float64Array` (NULL = NaN). Dates are epoch milliseconds.
- **Tags** (genre, country, theme): a value dictionary plus offsets both ways, so "tags of a copy" and "copies with a tag" are both a slice.
- **Credits**: grouped by title key in billing order, plus a per-person list. Ties on `sortOrder` (142k on live data: directors and writers restart at 0) are ordered as the database returns them: kind name, person id, role (bytes), the unique index's order, which SQLite's sort keeps. Kinds are a dictionary.
- **Groups**: copies sorted by groupKey (as pool id), so every version of a title is one run.
- **People search** (`ps.*`): `content/peopleSearch.ts`'s layout, computed from the credits already read (major credits: director, creator, first 10 billed cast; numbered most first, then by id). Names and photos stay in the pool. `peopleSearch.ts` makes its index from these sections when the setting is on, and does not run its own worker build.
- **Person details** (birthday, biography...) are sparse: rows only for people that have any.
- **IPTV list entries**: each entry is its key list ("shape", four on live data) plus each value's JSON text from the pool. `listItem(k)` rebuilds the exact cached JSON; `listField(k, key)` reads one value without rebuilding the entry. Each entry's item id, with an index by (type, id).
- **Title search**: built with `normalizeText` from `content/searchIndex.ts` (passed to the worker as source, so there is one normalizer): sorted ASCII vocabulary of words and joined word pairs, postings per term, an exact-term hash table for the typo pass, and each entry's normalized title and year.

Lookups are binary searches over sorted arrays (copy id, person id, title key, TMDB id); no Maps are kept.

## Build

- A worker thread with its own read-only connection, inside one read transaction: the snapshot is one moment of the database, and its version is `MAX(seq)` of `catalog_changes` read in that transaction.
- Reads a page of 4,000 rows at a time, which SQLite packs into one JSON text (`json_group_array`). SQLite's JSON writes a REAL with 15 significant digits (0.1 + 0.2 came back as 0.3), so REALs are sent as `{"r": "<17 digits>"}` and turned back into the exact double. The driver then makes one string per page instead of one value per cell. Paging also bounds the driver's native row queue (streaming with `each` queued rows natively, +863 MB).
- Text interning is an open-addressing table over typed arrays (a `Map` of 2 million strings took most of a 164 MB heap). Search words (titles and people) use the same kind of table over bytes, with a "last item" array instead of a `Set` per item: as `Map`s of 600k strings they were most of an 85 MB worker heap (now 19-32 MB).
- Stages drop what they no longer need: the credits in read order once sorted copies exist, the intern table before the last stage.
- The checksum (sha1) is computed in the worker; the buffers are transferred to the main thread, not copied.
- Never `terminate()` the worker (it holds sqlite3; that aborts the process) and never give it an old-generation memory cap (same).

## File

`<data>/catalog/snapshot-<version>.bin`: header JSON, then each section as raw bytes, 8-byte aligned. Written to a `.tmp` file and renamed. Loading reads and checks the checksum in a worker and transfers the one buffer; the main thread only creates views. A file of another format version, or with a bad checksum, is ignored and the snapshot is rebuilt.

## The "All" view (views.ts)

Same answers as `catalogUnion.ts` (`test/catalog-views.test.ts` compares them with `SearchIndex`).

- A view per (profile, type) is an index array over snapshot entries: the visible categories in genre order (hidden ones left out at read time, as before). Overrides (hidden, moved, renamed, sorted, moved in) are applied by the rules of `applyOverridesToUnion`, as positions and renames; a page rebuilds only its 14 entries.
- Search is `SearchIndex`'s algorithm on the packed index, restricted to visible entries. The typo pass runs when no visible title has the word as a prefix (the old index only held visible titles, so a word found only in a hidden category must still fall back to one edit). Ties keep list order.
- Changed lists: the snapshot records each list's cache write version before reading. Per request each visible list's version is compared (as the union's fingerprint did). A list written since is read once: equal to the snapshot's (the daily refresh mostly rewrites lists unchanged), it is marked current again; otherwise it is kept, parsed, until the next rebuild. After a restart, the change log names the lists written since the saved file.
- With the setting on the union is not built: requests wait for the snapshot (`catalogReady`), loaded from its file at start. If the snapshot cannot be built at all, the union answers as before.

Heap for "All": the views cost about 3 MB; the snapshot itself is shared by every reader.

## Discover cards (cards.ts)

`titleRows(ids)` gives the content_meta columns and genre/country tags of a page of titles. A title whose row or tags were written after the snapshot was built, or that is not in it, is read from the database. `catalogChanges()` (store.ts) knows which: one indexed read of the change log per call, returning only rows newer than the last call, so a write made a moment ago is seen.

## Details, versions, cast (cards.ts)

- `titleWithGroup(id)`, `variantRows(id, hidden)` and `titlePeople(keys)` answer what `titleDetails` and `/discover/variants` read with `findByPk`, `findAll({ groupKey })` and `peopleOf`. Versions are ordered representative first, then by name in byte order (SQLite's BINARY collation), ties in stored order.
- A group is read from the database when any title changed since the build belonged to it then or belongs to it now (the changed titles' current groupKeys are read once per change). A cast list is, when its credits changed or any person on it did.
- `personTitles(id)` is `people.ts` `personCredits` over the snapshot (a person's credits are kept in stored order, as the database lists them by person). It reads the database whenever any title, tag or credit changed since the build, or the person did: which titles are theirs could be anything then.

## Shadow check (shadow.ts)

While the snapshot answers Discover's title data, 1 request in 20 is also answered from the database in the background and compared (rows as values, tags, versions, cast lists, a person's titles). At most one check runs at a time and at most one a second; a check during which the database changed is skipped. Differences are counted, the latest is kept with its place in the answer, and a warning is logged at most once a minute. Admin Overview shows the count under "Needs you" (`needs.catalogDifferences`) and the snapshot's version, size and checks (`health.catalog`). The "All" lists have no shadow: their old answer needs the union this replaces; they were compared off vs on before the switch.

## Answer versions (infra/answerVersion.ts)

With the snapshot on, every /api answer carries `X-Catalog-Version` (Home also `X-Home-Version`). The apps repeat it as `v=` on catalog GETs; an answer to the current version is `private, max-age=1 year, immutable` (infra/httpCaching.ts), so a screen visited again comes from the device's HTTP cache with no request. The version covers the server's start (random id: new code never serves old cached answers), the change log position (read by the store's 5 s poll), overrides, Discover cache clears (enrichment, library scans, edits), video quality reports, setting changes and the active profile. Home adds what that viewer's Home depends on (`content/home.ts` homeVersionOf, see docs/skill-home-rows.md): playback progress never moves the catalog version, and one viewer's playback never replaces another's cached Home. With the snapshot off there is no version and caching is as before.

## Changes and rebuilds

- An UPDATE is logged only when a served column changed. Not served (`changes.ts` NOT_SERVED): content_meta `updatedAt` and the enrichment schedule's `backdropCheckedAt`, `omdbCheckedAt`, `ratingsCheckedAt`, `detailsCheckedAt`; `updatedAt` of overrides and genres; the list cache's `expiresAt`. Every other column counts, including columns added later (read from the table when the triggers are made); inserts and deletes always count. The reason: the daily warm rewrites each unchanged category list to extend its expiry, and that must not move the catalog version (all apps would fetch their screens again) or schedule a rebuild. `xtreamCache.set` of the same value keeps the key's in-process version too, when the previous value is known (nothing pending, memory copy equal). `test/catalog-noop-changes.test.ts`.
- A trigger deletes the key's row and inserts a new one. It never uses `INSERT OR REPLACE`: SQLite applies the outer statement's conflict handling inside triggers, so under an upsert (what `xtreamCache.set` and Sequelize `upsert` send) the trigger aborted the write itself, and under `INSERT OR IGNORE` it kept the old sequence number and lost the change. A NULL key is skipped. Switching on always recreates the triggers (`test/catalog-changes.test.ts`).
- Triggers (installed only while the setting is on) log `title`, `tags`, `person`, `credits`, `override`, `genre_overrides`, `genres` and `list` (only `vod_streams_*` and `series_list_*` cache keys) changes, one row per key.
- `store.ts` polls the version every 5 s; it rebuilds once changes have waited 60 s, at most every 10 minutes, and only when they are worth it, because a build writes the whole file (236 MB for 132k titles). Worth it (`changes.ts` isWorthAFile, Rust `is_worth_a_file`): changed lists of 2 MB together as stored (about 10 MB held unpacked), a changed category, 5% of the people or of the titles' credits, a quarter of the titles; or the file is 12 hours old; or the last build failed. Shares, so a new install fills up quickly. The waiting changes are counted once a minute at most. Until the rebuild only people search and the People tab are behind: new people are missing, removed ones still listed, names, photos and numbers of titles as they were; their answers are then not kept for a year. `test/catalog-worth.test.ts`. Such a build waits for its turn among the other heavy background work (`src/infra/heavyTurn.ts`; in Rust `rust/crates/base/src/heavy_turn.rs`); one a viewer may be waiting for (no usable file, a profile switch) does not. The old snapshot keeps answering until the new one is ready (swap: under 1 ms).
- A saved file older than the database is served at start (lists are checked per request); the usual poll builds a current one when the rule above says so, 10 minutes after the load at the earliest. Built at once at the start: no file, or one that cannot be used (another format, damaged, newer than the change log); and, while the old file is served, one whose active profile was chosen or changed after its build began (`config_profiles.updatedAt` against the header's `builtAt` less 10 minutes: the header names no profile). A profile switch while running builds at once too. `test/catalog-start.test.ts`; the Rust keeper does the same (`catalog_keeper.rs`, `State::begin`).
- Title, tag, credit and person changes between rebuilds: each reader checks the change log and reads the database for what changed.

## Size and cost (working copy, 132k copies, 412k people, 1.1M credits, 132k list entries; measured 2026-10, not re-checked)

| | |
| --- | --- |
| Build | about 22 s, all in the worker; also builds the title and people search indexes |
| Size | 198 MB (text pool 103 MB, title search 9.5 MB, people search 16 MB) |
| Peak memory while building | +334 to +382 MB: the new snapshot plus build tables, freed at the end |
| Main-thread pauses during a build | at most 31 ms |
| Load from file at start | 0.6-0.9 s |

Memory with the snapshot held: about 320 MB steady, about 680 MB at the peak of a rebuild (old and new side by side).

## Without holding it in memory

Three settings (group Catalog) decide where the build runs and how long the copy stays in memory.

- `catalogBuild`: `worker`, or `process`: a child Node process builds the file, writes it and exits (`buildProcess.ts`), so the build's memory never belongs to the server. Same bytes as the worker's file. It gets no secrets in its environment; after two failures in a row the worker is used until the restart.
- `catalogBuild` = `rust` (the default): the server's own Rust program builds the file (`portalcast catalog-build`, rust/crates/titles/src/catalog_build*.rs), byte for byte the same, reading row by row. Only behind the front door, which names itself in `PORTALCAST_FRONT_PROGRAM`; without it the `worker` builds, or `process` when `rust` was chosen in Admin; when it fails, the `process` build runs in the same turn, and after two failures in a row Rust is left alone until a restart. It refuses values it cannot read exactly as Node does (odd dates, numbers past JavaScript's range).
- `catalogHold`: `onDemand` (the default; only behind the Rust front door without TLS in Node, otherwise as `always`), or `always` (the way back, applies at once). With `onDemand` the server reads only the header at the start and keeps the file's version and header. Cards, details, cast and category lookups read the database; the "All" pages and people search load the snapshot when asked and drop it after 5 idle minutes. With no usable file and none that can be made (a full disk) the union and a people index of its own answer, as without the snapshot, until there is a file (one log line). Builds, loads and index builds take turns (`withHeavyLock`).

The answer version and the rebuild poll go by the newest usable copy, the file's or the one in memory (`heldCatalog`), never by whether one is loaded.

## Tests

- `test/catalog.test.ts`: a small database with the edge cases (texts across chunk ends with 128-byte chunks, empty vs NULL text, leading BOM, multi-byte text, numbers that do or do not fit 32 bits, orphan tags and credits, sparse person details, list entries of every shape including `null` and arrays, compressed cache values), the file round trip, and a damaged file being refused.
- `test/catalog-process.test.ts`, `test/catalog-hold.test.ts`, `test/catalog-hold-late.test.ts`: the child's file equals the worker's, a killed child leaves nothing, loading on demand and dropping, broken files, switching both ways.

## What Node builds behind the front door (`discoverHold`)

Setting `discoverHold`, default `onDemand`. Rust answers Discover, Home, people and searches, so Node builds its own Discover
index, Home facts, category lists and search indexes only for a request Rust leaves to it, and lets go of
them after 10 idle minutes (src/content/discoverHold.ts). `always` keeps them ready. It counts
only behind the front door with `catalogSnapshot` on. Admin's titles per category come from one count kept
until the catalog changes. When Home in Rust misses an online list it asks for it
(`POST /__front/home-wanted {countries}`) and answers once Node has sent it.
