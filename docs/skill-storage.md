# Storage layout

How title data is stored. The one-time storage steps are in `src/db/storageMigrations.ts`; Rust's schema step (`rust/crates/base/src/schema.rs`) creates the same tables before Node starts.

## Tables

| Table | One row per | Notes |
| --- | --- | --- |
| `content_meta` | Catalog copy (IPTV entry or library title) | Details, artwork, ratings, `trailerKey`; copies of a title share a `groupKey` |
| `people` | Person | `tmdbPersonId` (unique), name, photo (TMDB w185 photos stored as the file path, `content/people.ts` expands them) |
| `title_people` | Person in a title | `titleKey` = `movie:<tmdbId>` / `series:<tmdbId>`, or the content id for a title TMDB does not know; a locked NFO keeps its own list under the copy's content id, read first |
| `episode_index` | IPTV episode | `episodeId` (integer key), `seriesId`, `episode` number (`content/episodeIndex.ts`) |
| `xtream_cache` | Cache key | Values over 2 KB stored zlib-compressed as BLOBs; `services/xtreamCache.ts` reads both forms |

## What is not stored (removed by the storage steps)

- `ep_info_*` (one row per episode): `episode_index` holds it.
- `vod_cmd_*`, `ep_cmd_*`: never read.
- `vod_info_*`: its two uses (stream label, broken-stream check) read the in-memory catalog (`catalog/all.ts` `allItem`: the snapshot view, or `catalogUnion` with the snapshot off).
- `tmdb_web_*`: catalog pages read artwork and trailers from `content_meta`.
- Full raw TMDB answers (`tmdb_movie_*`, `tmdb_tv_*`) of enriched titles; "not found" answers stay, so failed searches are not repeated.
- Expired `content_cache` rows (pruned nightly), and the unused tables `content_meta_backup`, `strm_movies`, `strm_series`.
- `content_people`: `people` + `title_people` hold it.

`series_info_*` and the category lists are kept (compressed): `warmSeriesInfoCache()` decides what to fetch from `series_info_*`, and deleting it forces a full rebuild (see [[skill-database#Scheduled Cleanup]]).

## How the steps run

At startup, after settings load and before the server listens: a full copy of the database is saved (`backupBeforeChange("storage-migration")`), then each step runs once and is recorded in `system_config.storage_migrations`. Every step is safe to run again (tested: a second run changes nothing), so a start interrupted halfway finishes on the next one.

## No repeated data: keys the database enforces

Each table has a natural key, and the database refuses a second row with it. Writers use `INSERT OR IGNORE` / upserts, never "read, check, insert".

| Table | Unique key | Index | Owner (only writer) |
| --- | --- | --- | --- |
| `content_genres`, `content_countries`, `content_themes` | (value, contentId) | `idx_<table>_value_contentId` (UNIQUE) | `content/tags.ts` |
| `title_people` | (titleKey, kind, personId, role) | `idx_title_people_title` (UNIQUE, `IFNULL(role, '')`) | `content/people.ts` |
| `people` | TMDB person id | `tmdbPersonId UNIQUE`; `idx_people_name` for name lookups | `content/people.ts` |

- `content/tags.ts` replaces a title's tags as a set, each value once (TMDB and NFO lists can repeat a genre; that is how 8 repeated rows got in).
- A name-only credit (NFO cast, no TMDB id) is the TMDB person when the full name has two or more words and exactly one TMDB person carries it; otherwise a separate name-only person. One-word and shared names are never guessed.
- Watch progress has one writer too: `content/viewers.ts`, the in-memory viewer store ([[skill-user-system]]).
- `test/ownership.test.ts` fails if any other module writes these tables (`npm test`; it also checks its own patterns catch the write forms used here).
- Storage steps `unique-tags`, `unique-credits`, `merge-name-only-people` brought older databases to these keys.
- All of this packed in memory for reading: [[skill-catalog-snapshot]].

## A full, read-only or damaged disk

- **Nearly full** (under 1 GB, on a small disk under a twentieth of it; over with half as much again): the least recently used pictures go until there is room, and none is kept meanwhile (`base/disk.rs` `PICTURES`, `cleanup.rs` `give_way`). Looked at every 10 minutes and as soon as a picture finds the disk full. When their going makes no room (a snapshot, a quota) it ends after 64 MB, until the disk was well again. Nothing else is deleted for room. Only where `df` is (not Windows); a share that hangs is given 5 seconds.
- **Every file is written beside its place and renamed**, so half a file never counts: pictures, playlists, the catalog's file, `imdb.db`, `online-lists.json`, backups.
- **The Stalker sign-in is noted in the database before it goes out**, and does not go out when it cannot be: a server that restarts again and again on a full disk would else lock the account. A session there is, is renewed without a note.
- **Read-only:** `provider.lock` is taken on the file from before (without a lock there, as on some NFS shares, nobody asks the provider), the stored session is renewed. Writing again needs a restart.
- **Damaged:** the backup (04:00) and the check (05:00) begin with SQLite's `quick_check`. Damage to the file itself: no copy, none deleted, nothing repaired, and the owner reads what was found and of which day the last good backup is. Going back to it loses what was saved since, so it is the last way, by hand. Values that break a table's rule (`NULL value in`, `CHECK constraint failed`) are only a log line, `database_values_break_rules`.

## Nightly jobs

- "Back up the database" (04:00): not begun without room for the copy and 100 MB; one that failed is tried again after 1, 2, 4 and 8 hours; with a last copy older than 2 days it is due 10 minutes after the start (looked at by the jobs' worker, 10 seconds at most).

- "Remove unused cast lists" (`tidyPeople`): lists of titles no longer in the catalog, then persons in no list.
- "Remove expired page answers": expired `content_cache` rows.
- "Check stored data for repeats" (`services/integrity.ts`, job `integrity`, 05:00): counts repeated tags and credits, orphan tags, name-only duplicates and split titles on its own read-only connection (about 3 s, never blocking requests); repairs orphan tags and name-only duplicates through their owners; anything left shows in admin Overview "Needs you" (`dataIssues`). Split titles (kept apart on purpose) are reported, not counted as problems.

