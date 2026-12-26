# Discover — Skill Reference

Netflix-style genre/country/language/theme browse + "Because You Watched" recommendations, built on top of a TMDB-enriched catalog cache (`ContentMeta`) that sits alongside — not instead of — the existing portal-driven browse (StalkerV2/Xtream).

Related: [[skill-titles-and-tmdb]] (cleaning, grouping, TMDB matching, fix-up steps), [[skill-database]], [[skill-xtream-provider]], [[skill-stalker-provider]], [[skill-content-lifecycle]]

**Who answers.** Behind the Rust front door Rust answers facets, browse, rows, similar, variants, recommendations, details, the people routes, My List and the viewer lists (`rust/crates/discover/src/discover_index.rs`, `discover_route.rs`, `cards.rs`, `similar.rs`, `viewer.rs`; the list is in `docs/rust-server-plan.md`, "Where it stands"). Node's routes in `src/routes/discover/index.ts` stay for the ways back (`RUST_LEAVE`) and for requests Rust leaves to it. Both read an **in-memory index**: Node's is `src/content/discoverIndex.ts` (posting lists per genre/country/theme/channel; with `discoverHold` = `onDemand`, the default behind the front door, built only when a request reaches Node and dropped after 10 idle minutes, see [[skill-catalog-snapshot]]); Rust has its own (about 4 MB, rebuilt in the background when titles, tags or genres change). Cards carry a cleaned `name`, `description`, `network`/`network_logo` (channel badge); facets carry `networks` (with logos) for **type=series only**, listing channels that exist in Live TV plus streaming platforms.

---

## Data model

Four tables, all keyed off `ContentMeta.id` (`"movie_{stream_id}"` / `"series_{series_id}"`):

- **`ContentMeta`** (`src/models/ContentMeta.ts`) — one row per catalog item: poster/backdrop (regular + HD-only variant), year, `originalLanguage` (ISO 639-1, TMDB-only field), `tmdbId`, `source` (`tmdb`/`provider`/`none`), `cast`/`director`, `enrichedAt`, `portalCategoryId` (the category it was actually enriched from — not re-derived later, see comments in `metaEnrichment.ts` for why that's unreliable), and the variant-grouping fields below.
- **`ContentGenre`**, **`ContentCountry`**, **`ContentTheme`** (`src/models/`) — one row per `(contentId, value)` tag. Each also carries a denormalized `isRepresentative` boolean mirrored from `ContentMeta` (see Performance below — this is not optional, it's what keeps facet/browse queries off a full join).

### Variant grouping (`groupKey` / `isRepresentative` / `trimmedName`)

Catalogs list the same real title multiple times per language/dub/quality variant (e.g. "ABC Tamil", "ABC South Dub", "ABC Telugu"). To show one card per title:

- `groupKey` — shared by every variant of the same title: `{type}:{cleaned name}:tmdb{id}` for TMDB-matched rows (name **and** id must agree), `{type}:{cleaned name}:{year}` otherwise. See [[skill-titles-and-tmdb]] for why not the TMDB id alone.
- `trimmedName = stripReleaseNoise(name)` — case-preserved cleaned title shown to users, computed once at enrichment time (not per-request).
- `isRepresentative` — exactly one `true` row per `groupKey`, recomputed by `recomputeRepresentatives()` (prefers TMDB-sourced, then has a poster, then most recently enriched). Browse/facets/recommendations all filter on this flag; the rest of a group is reachable via `/api/v2/discover/variants`.

`normalizeTitleKey()` (`src/content/titleClean.ts`) collapses a mid-title colon (`"Title: Sub"` vs `"Title Sub"`) into the same key; display-facing `trimmedName` keeps the colon, only the grouping key strips it. Otherwise the same show lands in two groups depending on the punctuation the provider or TMDB returned, and gets two Discover cards.

### One-time reconciliation (`src/content/reconcileDuplicateGroups.ts`, `npm run reconcile-groups`)

A change to grouping or year rules applies only to newly enriched rows; older rows can sit in duplicate groups. This script re-buckets every existing row by the fixed `normalizeTitleKey()`, then within each name-bucket only merges rows that are safe to merge (same year, or one side missing a year) — two same-titled rows with two different non-empty years (e.g. a 1959 vs. 2024 remake) are left alone since those are genuinely different shows. Merging deletes the losing rows' tag rows and `ContentMeta` row (keeping the same "TMDB-sourced > has poster > most recently enriched" tie-break as `hideTitle`'s sibling-promotion), repoints any `UserProgress.mediaId` that happened to match a loser's id, and recomputes the winner's `groupKey`/`year`/`isRepresentative`. Run it once after a change to those rules; it is a cosmetic dedup, not a correctness fix.

## Enrichment pipeline (`src/content/metaEnrichment.ts`)

`enrichContentMeta({ includeBackdropBackfill? })` — runs after every catalog warm (at startup and every 24 h; it only enriches rows without `enrichedAt`, so after the first full pass it is cheap); the admin endpoint below also triggers it, with the backdrop backfill. Runs, in order:

0. `runFixups()` — one-time repair steps, each recorded once done ([[skill-titles-and-tmdb]]).
1. `enrichMovies()` / `enrichSeries()` — walk every genre's cached `vod_streams_*`/`series_list_*` list, skip anything with `enrichedAt` already set, resolve TMDB meta (`resolveMeta()` — TMDB is the only source of `originalLanguage` and themes, so it's always attempted even when the provider already has genre/country), fall back to provider-supplied genre/country when TMDB has no match (stored with `enrichedAt`, never asked again), then `upsertContent()` (one transaction per title — upsert + all 3 tag-table replacements, to avoid multiple SQLite lock acquisitions per title).
   - **Three outcomes** (`content/tmdb.ts` `Asked`: `found` / `none` / `unanswered`). `none` is a 404 or an empty search; `unanswered` is no key saved, timeout, network error, 401, 429, 5xx. Only found and none are stored (and cached as `tmdb_*` / `_not_found`). After `unanswered`, `resolveMeta()` returns the portal's data with `unanswered: true`: a new title is stored with `enrichedAt` NULL (still listed, sorted last in `enrichedAt` order), an existing open one is not rewritten, nothing is cached, and the next run asks again. A 400/422 for one title is also no answer (open, not "none"). `AskState`: at the 10th title in a row without an answer TMDB is asked whether it answers at all (`tmdbReachable()`, `/configuration`): if yes (titles refused one by one) the count restarts; if no the pass ends with one warning (reason, never the key). Titles not yet in `content_meta` are still stored from portal data, the rest wait. The same state guards the year fix, retry of unmatched, channel re-clean and IMDb retry; a fix-up step returns false (not marked done, runs again next time, later steps still run) when its pass was stopped or more than 2 % of its titles (and at least 10) got no answer (`tooManyOpen`); the year fix also leaves a title without a provider list entry untouched and its step open, and the IMDb retry cursor stays at the last row looked at. Retry of unmatched, re-clean and the year fix put a kept answer back when TMDB gives no new one, and re-clean then changes only the cleaned name and group. `enrichLocalTitle`: a title already stored and matched (or pinned) is left unchanged with an error when TMDB does not answer; a new title with a pinned id is stored open from the basic data without a name search; without a key new titles are listed open as before (the scanner retries on its next scan). Season episode lookups (`tmdbEpisodes.ts`, `providerDoor.ts`) cache `_none` only for `none`.
2. `backfillPortalCategoryIds()` — one-time repair for rows enriched before that column existed.
3. `backfillBackdrops()` — only when `includeBackdropBackfill` is passed; re-fetches HD backdrop by stored `tmdbId` for rows still missing one. Excluded from the default path because it can't distinguish "not tried" from "TMDB genuinely has none" — would otherwise refetch the same rows forever.
4. `recomputeRepresentatives()` — two-step raw SQL (reset all, then pick one winner per `groupKey`) + mirrors the flag onto the three tag tables.
5. `clearDiscoverCache()`.

Triggered via `POST /api/admin/content-meta/enrich` (`src/routes/contentmanager/metaEnrichment.ts`); status via `GET /api/admin/content-meta/status`. Guarded by an `isEnriching` flag — re-triggering while a run is in progress is a no-op, not a queued second run.

### Pruning stale items (`hideTitle`)

Hiding keeps the admin's work: when a row has custom art locked or a pinned TMDB id, `removeTitle` first saves it in `system_config`, key `kept_title:<contentId>`, value `{"artLocked": {...}|null, "tmdbIdLocked": number|null, "poster": string|null, "backdrop": string|null, "backdropHd": string|null, "logo": string|null}` (texts cut at 1000 characters; an entry over 4000 characters is not kept; no lock or pin, no entry). `upsertContent` takes it back when the row is made again (locks and the four image columns), then deletes the entry; `customArtPath` falls back to it so other versions' `@<id>` pictures still resolve. The version shown after a hide is the best sibling by TMDB 4 + My Library 2 + poster 1, then newest `enrichedAt`, then the smaller id (as `recomputeRepresentatives`). A title that comes back with a pin (on its row or in `kept_title:<id>`) is looked up by that id, never by name; with no answer it is stored open with the pin back. A pass never overwrites a pin: `upsertContent` reads `tmdbIdLocked` again inside the write and writes nothing when it differs (only the admin's own Fix match ignores it), and an answer cached meanwhile by a Fix match is kept over the pass's. The hidden note (`hidden_titles`: `{ "<contentId>": { "category": string, "at": ms } }`, format unchanged) takes `at: now` when a stored title is hidden and is deleted when the title is stored again; the sweep ends progress only on an empty list with `total_items` present and 0. A 404 on a TMDB search (or `/find`) is no answer, `tmdbReachable()` needs real data; only a 404 on an id is "none". A title matched to none loses its old `tmdbId`; one TMDB gave no answer for keeps it.

Called from `routes/stalkerV2/movies.ts`/`series.ts` at click-time when a direct portal lookup for an already-enriched id comes back empty (item removed from the portal), **and** proactively by `sweepStaleContent()`'s rotating category sweep (no click needed). Deletes the `ContentMeta` row + its tag rows, strips the id out of the relevant `vod_streams_*`/`series_list_*` list cache (so it stops surfacing in regular search immediately, not just after the next warm cycle), deletes any orphaned `UserProgress`/Continue Watching row for the same id, and — if the pruned row was the group's representative — promotes the next-best surviving variant so the title doesn't vanish from Discover if a still-valid variant exists. Full detail (including why the proactive sweep only checks a few categories per run instead of the whole catalog) → [[skill-content-lifecycle]].

## Routes (`src/routes/discover/index.ts`)

All under `/api/v2/discover/`, gated by the Bearer-JWT check (Rust's route gate, or Node's global `onPreHandler` in `server.ts`); `/recommendations` also needs the decoded user id.

| Method | Path | Purpose |
|--------|------|---------|
| `GET` | `/facets` | Genre/country/theme/language values + counts; `networks` (channels/platforms, with logos) for `type=series` |
| `GET` | `/similar?id=` | More Like This: up to 20 titles of the same type by shared genres, cast/director and language (`content/home.ts` `similarTitles`, the scoring of "Because you watched X"), cached with Discover's answers |
| `GET` / `PUT` / `DELETE` | `/api/user/list`, `/api/user/list/ids`, `/api/user/list/{id}` | My List (`content/myList.ts`, table `user_list`, the only writer): saved titles per viewer (user + active profile), newest first, at most 1000, catalog ids only |
| `GET` | `/api/v2/home` | The personal rows, prepared per viewer: [[skill-home-rows]] |
| `GET` | `/browse` | Paginated listing (40), filterable by any combination of `genre`/`country`/`language`/`theme`/`network`/`type` |
| `GET` | `/recommendations` | Per-user "Because You Watched" — genre-overlap ranking from the user's own `UserProgress`, no cross-user data |
| `GET` | `/variants?id=` | All rows sharing the anchor row's `groupKey`, labeled by audio/subtitle language + quality tags (below) |

A version's label (`content/versionLabel.ts`, Rust `title_clean.rs` `version_label`; search results carry the same as `version_label`) says what tells the copies apart, never the title's name. Audio: the category's language, else the title's tag (`audioLanguageOf`); with neither, what an audio tag says ("Dual Audio"), "Dubbed" for a dubbed copy, else the title's original language, else "Original Audio".

Cards (browse, rows, recommendations), title details (versions, cast and crew) and the versions picker take their data from `content/catalog/cards.ts` (`titleRows`, `titleWithGroup`, `titlePeople`, `variantRows`): the catalog snapshot when the `catalogSnapshot` setting is on (a title written since the snapshot was built, per the change log read on each call, comes from the database), else the database ([[skill-catalog-snapshot]]).

`toMediaItem()` maps a `ContentMeta` row to the shape the webui's `MediaCard`/`MainContentGrid` already expects — matching the portal catalog's own field conventions (`screenshot_uri`, comma-joined `actors`) so Discover results render through existing components with no special-casing.

### Recommendations logic

Reads up to 40 recent `UserProgress` rows for the active profile, keeps only genuinely-watched ones (`completed`, or ≥20% watched — a few-seconds open/close isn't a taste signal), resolves each to a `ContentMeta` row via `meta.catalogId` (preferred; `movie_/series_{mediaId}` guess as a fallback for progress rows saved before `catalogId` existed), takes the top 5 genres by frequency across up to 20 of those, then ranks *all* matching candidates by genre-overlap count in SQL before limiting to `PAGE_SIZE` — a candidate pool truncated before scoring would silently drop the actual highest-overlap titles. Excludes anything sharing a watched `groupKey` (not just exact id — a different dub of an already-watched title isn't a new recommendation).

## Caching (`src/services/discoverCache.ts`)

A separate in-memory `NodeCache` from `xtreamCache` — this one caches *our own* DB aggregation results (facets/browse are identical for every user, no personalization), not upstream portal responses. `recommendations` is per-user and never cached here. TTL 10 min as a safety net; `clearDiscoverCache()` is called at the end of every `enrichContentMeta()` run and from `hideTitle()`. Rust keeps its own cached answers (`Cache-Control` max-age per route in `src/infra/httpCaching.ts` and Rust's answer cache).

`/browse` additionally caches the *resolved id set* for a given genre/country/theme combination separately from the full page result — so paging through one filter combination does not repeat the tag-table lookup and intersection.

## Performance — read before touching queries here

Joining `ContentMeta` to a tag table has taken the server down once and hung it once, so:

- `facetCounts()` filters to representative rows with `isRepresentative` denormalized onto the tag tables (kept in sync by `recomputeRepresentatives()`): a plain indexed `WHERE` on one table. A join back to `ContentMeta` makes every Discover page a full join across `content_genres` (~850k rows).
- `/browse` resolves matching `contentId`s from each tag table directly (indexed `WHERE`), intersects them in JS, then queries `ContentMeta` by `id IN (...)`. SQLite cannot use an index for `ORDER BY enrichedAt DESC LIMIT` once a join is involved: it sorts the whole joined set and never finishes at real data volume.

**Rule of thumb**: any new Discover query that needs both a tag-table filter *and* an `enrichedAt`/paginated sort must resolve the tag filter to an id set first (own query, own cache) and intersect in JS — never join the two directly in one query.

## Related but out of scope here

- `src/content/countryNames.ts` (`countryLabel()`, `COUNTRY_NAMES`) — ISO country code → display name, used by `tmdb.ts` (labeling TMDB's `production_countries`) and `db/index.ts` (a one-time migration). Not Discover-specific, just a shared lookup table Discover's `country` facet happens to depend on transitively.

## Who keeps the titles

Node, unless the container starts with `PORTALCAST_TITLES=rust` (needs `PORTALCAST_LISTS=rust`; what is missing is in the log line
`titles_kept_by`). Then `rust/src/title_side.rs` runs everything on this page and My Library, and answers Admin's routes for
titles; here every write of `content_meta`, the tag tables, `people`, `title_people`, `libraries`, `local_items`, `media_files` and
the keys named in `src/content/titlesFromRust.ts` is refused and logged. With the setting `catalogSnapshot` the catalog's file and
version are Rust's too; `src/infra/titleSideCalls.ts` says how a new version reaches both sides.
