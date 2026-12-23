# Content Lifecycle

How the server notices content the provider no longer has and cleans up after it, and how this differs from the age-based table clean-up.

Related: [[skill-discover]] (`ContentMeta` and tag tables), [[skill-xtream-provider]] (`XtreamCache`, the additive warm cycle), [[skill-database]] (scheduled clean-up), [[skill-user-system]] (`UserProgress`).

## Two mechanisms

1. **Old rows.** `runDbCleanup()` (`src/server.ts`, daily and at start) asks the Rust clean-up (`rust/crates/upkeep/src/cleanup.rs`, `POST /cleanup/daily`) to remove expired rows by age: guide rows, pairing codes, refresh tokens, broken-stream rows, and expired page answers (`POST /cleanup/pages`). Node does the same by the same ages only when the front door is not there. Nothing is deleted while the clock cannot be believed. Security events are purged by `rust/crates/net/src/security.rs`.
2. **A title the provider dropped.** There is no provider event for it, so the server notices: `hideTitle()` and `sweepStaleContent()` in `src/content/metaEnrichment.ts`.

## `hideTitle(contentId, category?)`

Takes a title out of what is shown: its `content_meta` row and tags, its entry in the category lists (`vod_streams_*` / `series_list_*`), and the next variant of its group is shown instead. It never touches progress, watched marks or My List, and never a title of another profile. Opening a title is one answer and can be wrong (provider error, stale category, other profile), so a hidden title that is listed again gets its row back and keeps everything viewers had. If someone has progress of it, it is noted in `system_config` under `hidden_titles` (`{ contentId: { category, at } }`).

When it was hidden is kept for a month under `hidden_at:<id>`, whoever has progress of it. An enrichment pass can hold a list for hours: `upsertContent` (`store_listed` in `rust/crates/titles/src/title_store.rs`) gets the time the list was read, and makes no row for a title hidden since. Only a list read later brings it back; passes that refresh existing rows never make one.

Any new "this content is gone" path calls `hideTitle()`. Callers: the title open (`src/routes/stalkerV2/openTitle.ts`) and the sweep.

## `sweepStaleContent()` and `sweepHiddenProgress()`

- Runs on the 24 h interval in `server.ts`, not at start. Each run takes a rotating slice of `SWEEP_CATEGORIES_PER_RUN` (5) categories (cursor `content_sweep_cursor` in `SystemConfig`) and calls `catchupScan({ genreIds, throttleMs, onRemoved })`; `onRemoved` calls `hideTitle`. Do not scan the whole catalog at once: removal is not time-sensitive, so the cost is spread over days.
- If another scan is already running (`catchupScan` returns false), the cursor does not move and the same slice is retried next run.
- `sweepHiddenProgress` runs after it. A noted title that is listed again is forgotten; one hidden for at least 7 days (`KEEP_HIDDEN_MS`) whose provider still answers an empty list in every category loses its progress. Without an answer it waits. Nothing else on the server ends progress without its viewer asking.

## `XtreamCache` is never purged by age

Write-once rows (`series_info_*`, `vod_info_*`) are never rewritten once complete, so their `expiresAt` freezes and eventually crosses any age threshold while still being read; deleting them forces a full catalog rebuild. An age purge needs either a scope of list-cache keys only (`vod_streams_*`, `series_list_*`) or a real last-read time.

## Backdrop backfill is manual

`backfillBackdrops()` (a retry pass for rows enriched before `backdrop`/`backdropHd` existed) runs only through `enrichContentMeta({ includeBackdropBackfill: true })`, and the only caller that passes it is `POST /api/admin/content-meta/enrich` (`src/routes/contentmanager/metaEnrichment.ts`). The normal enrichment (`resolveMeta()`) fills both fields for new rows. At `THROTTLE_MS` (350 ms) a 100k-row catalog takes hours: run it once, by hand.

## Key files

- `src/content/metaEnrichment.ts`: `hideTitle`, `sweepStaleContent`, `sweepHiddenProgress`, `backfillBackdrops`, `enrichContentMeta`
- `src/services/xtreamCache.ts`: `catchupScan` (`CatchupScanOptions`: `genreIds`, `onRemoved`, `throttleMs`), the warm functions (additive, not part of the sweep)
- `src/routes/stalkerV2/maintenance.ts`: manual `POST /api/v2/catchup-scan` (full catalog, no throttle, no hiding)
- `src/server.ts`: the sweep interval and `runDbCleanup`
- `rust/crates/upkeep/src/cleanup.rs`: the nightly clean-up
- `src/models/SystemConfig.ts`: sweep cursor, `hidden_titles`
