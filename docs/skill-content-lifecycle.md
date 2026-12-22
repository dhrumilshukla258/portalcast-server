# Content Lifecycle — Skill Reference

How the server notices content the upstream Stalker/Xtream provider no longer has, and cleans up after it — plus the related but separate table-level cleanup jobs. This logic was scattered across three docs before this session (a `hideTitle()` mention in [[skill-discover]], a stale `XtreamCache` cleanup snippet in [[skill-xtream-provider]], and nothing in [[skill-database]] for the daily purge job) and is consolidated here since it's a cross-cutting concern none of those docs individually own.

Related: [[skill-discover]] (owns `ContentMeta`/tag tables this reads and mutates), [[skill-xtream-provider]] (owns the `XtreamCache` this reads from and the additive warm-cycle this is *not* part of), [[skill-database]] (owns the scheduled `runDbCleanup` job), [[skill-user-system]] (`UserProgress`, cleaned up as part of pruning).

---

## Two different problems, two different mechanisms

1. **"We have a cache/table row that's just old"** — handled by `runDbCleanup()` in `src/server.ts`, a daily interval + startup call. See [[skill-database#Scheduled Cleanup]] for the full table.
2. **"The provider removed a title we still think exists"** — handled by `hideTitle()` + `sweepStaleContent()` in `src/content/metaEnrichment.ts`, described below. This is the harder problem: there's no provider event for "this was deleted," so the server has to notice on its own.

---

## `hideTitle(contentId, category?)` and `sweepHiddenProgress()`

`hideTitle` takes a title out of what is shown: its `content_meta` row and tags, its entry in the category lists, and the next variant of its group becomes the one shown. **It never touches progress, watched marks or My List**, and never a title of another profile. If someone has progress of it, it is noted in `system_config` under `hidden_titles`.

`sweepHiddenProgress` (part of the daily sweep) looks at the noted titles: one that is listed again is forgotten there and has everything it had; one hidden for at least 7 days whose provider still answers an empty list for `*` loses its progress. Nothing else in the server ends progress without its viewer asking.

## Backdrop enrichment — manual-trigger-only, not automatic

Worth stating plainly since it's easy to assume otherwise: `backdropCheckedAt`/`backfillBackdrops()` (`src/content/metaEnrichment.ts`) is **never** part of the automatic startup/24h cycle. `enrichContentMeta()` only runs the backdrop backfill when called with `includeBackdropBackfill: true`, and the *only* caller that ever passes that flag is the manual admin endpoint `POST /api/admin/content-meta/enrich`.

This doesn't mean backdrops are generally missing — most of the catalog gets `backdrop`/`backdropHd` populated automatically as a side effect of the normal TMDB metadata fetch (`resolveMeta()`, which runs on every automatic enrichment pass and pulls both fields from the same TMDB response). `backfillBackdrops()` specifically exists as a narrower *retry pass* for rows enriched by an older version of the code, before `backdrop`/`backdropHd` existed as fields at all — it revisits already-enriched legacy rows using their stored `tmdbId` to fetch just the images, something the normal one-pass-per-row enrichment (which skips anything with `enrichedAt` already set) would never do on its own.

At `THROTTLE_MS` (350ms) pace with no batch cap, backfilling a 100k+ row catalog takes hours — expected to be run once, left running, by an admin, not on any schedule.

---

## Key Files

- `src/content/metaEnrichment.ts` — `hideTitle()`, `sweepStaleContent()`, `backfillBackdrops()`, `enrichContentMeta()`
- `src/services/xtreamCache.ts` — `catchupScan()` (`CatchupScanOptions`: `genreIds`, `onRemoved`, `throttleMs`), `warmVodCache()`/`warmSeriesCache()` (additive-only warm cycle, separate from catchupScan's reconciliation)
- `src/routes/stalkerV2/maintenance.ts` — manual `POST /api/v2/catchup-scan` endpoint (calls `catchupScan()` with no options — full catalog, no throttle, no pruning side effect)
- `src/server.ts` — wiring for `sweepStaleContent`'s 24h interval call (startup-only invocation deliberately removed, see above), plus the unrelated `runDbCleanup()` (see [[skill-database]])
- `src/models/SystemConfig.ts` — stores the sweep's rotating cursor (`content_sweep_cursor`)
- `src/models/UserProgress.ts` — ended only by `sweepHiddenProgress()`, see [[skill-user-system]]
