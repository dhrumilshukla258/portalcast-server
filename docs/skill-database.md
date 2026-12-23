# Database Schema — Skill Reference

SQLite via Sequelize-TypeScript. DB path resolved by `src/infra/paths.ts` (`databasePath`, re-exported by `src/db/index.ts`). All models are registered in `initDB()`'s model list. Behind the Rust front door Rust creates and updates the schema before Node starts (`rust/crates/base/src/schema.rs`, from `rust/schema/schema.sql`, which `gen-schema.ts` records from Node's own result); Node's `initDB()` then finds nothing to do. A schema change therefore needs both: the Node step and a regenerated `schema.sql`.

Related: [[skill-discover]], [[skill-user-system]], [[skill-profiles-epg]], [[skill-content-lifecycle]] (scheduled cleanup + content pruning)

---

## DB Path Resolution

Priority order:
1. `SQLITE_DB_PATH` env var (if points to dir → `{dir}/database.db`; else used as literal path)
2. `./database.db` (if exists)
3. `./database.sqlite` (if exists)
4. Default: `./database.db`

Export: `databasePath`. The data folder is its folder (`dataDir`).

---

## All Models

| Model | Table | Purpose |
|-------|-------|---------|
| `Token` | `tokens` | Stalker auth tokens (restored on startup) |
| `SystemConfig` | `system_config` | Key-value store (sweep cursor, fix-up steps, title words, settings) |
| `ConfigProfile` | `config_profiles` | Multi-portal configs (one active at a time) |
| `Channel` | `channels` | Live channels (profile-scoped) |
| `Genre` | `genres` | Channel/VOD/series categories (profile-scoped) |
| `EpgCache` | `epg_cache` | Gzip-compressed XMLTV EPG data |
| `XtreamCache` | `xtream_cache` | Persistent content cache (24h TTL; values over 2 KB zlib-compressed, [[skill-storage]]). **Never purged by age** — managed exclusively by the warm cycle's diff logic: write-once per-item rows like `series_info_*` look old but are still read, and deleting them forces a full catalog re-fetch. |
| `GenreOverride` | `genre_overrides` | Category renames, hides, sort order, virtual categories |
| `ContentOverride` | `content_overrides` | Item renames, hides, moves, sort order |
| `User` | `users` | Auth users |
| `DeviceCode` | `device_codes` | TV device auth codes. Deleted on successful pairing; expired rows are purged by the daily cleanup, see [[#Scheduled Cleanup]] |
| `UserProgress` | `user_progress` | Per-user watch progress |
| `ContentCache` | `content_cache` | Generic API response cache (kept answers, e.g. `*-detail-v2:*`) |
| `ContentMeta` | `content_meta` | TMDB-enriched catalog cache powering Discover — see [[skill-discover]] |
| `ContentGenre` | `content_genres` | Discover genre tags, one row per `(contentId, value)` — see [[skill-discover]] |
| `ContentCountry` | `content_countries` | Discover country tags — see [[skill-discover]] |
| `ContentTheme` | `content_themes` | Discover theme tags (curated TMDB keyword buckets) — see [[skill-discover]] |
| `StreamFailure` | `stream_failures` | Broken-stream tracking, unique on `(profileId, itemType, itemId)` — see [[skill-stream-failures]] |
| `MediaInfo` | `media_info` | Measured resolution/frame rate per title, reported by players |
| `SubtitleFile` | `subtitle_files` | Downloaded subtitles as WebVTT, keyed by source + id — see [[skill-subtitles]] |
| `SecurityEvent` | `security_events` | Security log (failed sign-ins, bad tokens, hostile requests), 30-day retention. Behind the Rust front door, Rust writes these rows (rust/crates/net/src/security.rs) and the nightly clean-up purges them (rust/crates/upkeep/src/cleanup.rs); Node only reads them for Admin › Security |
| `RefreshToken` | `refresh_tokens` | Issued refresh tokens (hashed), rotation and revocation — see [[skill-auth-system]] |
| `SubtitleChoice` | `subtitle_choices` | The subtitle a viewer picked per title — see [[skill-subtitles]] |
| `Library`, `LocalItem`, `MediaFile` | `libraries`, `local_items`, `media_files` | My Library — see [[skill-local-library]] |

Tables created by raw SQL in `initDB()` (no model): `user_list` (My List), `people`, `title_people`, `episode_index` ([[skill-storage]]); `catalog_changes` and its triggers exist only while `catalogSnapshot` is on ([[skill-catalog-snapshot]]).

---

## Key SystemConfig Keys

| Key | Value |
|-----|-------|
| (sweep cursor) | Rotating-category cursor for the automatic stale-content sweep — see [[skill-content-lifecycle]] |
| `meta_fixup_steps` | Names of the one-time catalog fix-up steps already run — see [[skill-titles-and-tmdb]] |
| `storage_migrations` | Storage steps already run — see [[skill-storage]] |
| `title_words_<profileId>` | A profile's title-word changes — see [[skill-title-words]] |
| `episode_watch` | New-episode check state — see [[skill-home-rows]] |
| `channel_logos_tmdb` (in `xtream_cache`) | Channel → TMDB network logo, misses retried weekly — `src/content/channels.ts` |

**Legacy rows left in existing databases** (nothing reads or writes them; harmless): `SystemConfig` keys `playlist_cache`, `vod_cache`, `vod_cat_version`, and the `strm_movies` / `strm_series` tables (no models, so `sync()` ignores them).

---

## Override Tables Detail

### GenreOverride

| Field | Type | Purpose |
|-------|------|---------|
| `genre_key` | STRING PK | `{type}_{id}` e.g. `movie_42` |
| `display_name` | STRING | Renamed title (null = no rename) |
| `hidden` | BOOLEAN | Exclude from responses |
| `sort_order` | INTEGER | Custom position (null = original order) |
| `virtual` | BOOLEAN | User-created category |
| `virtual_title` | STRING | Name of virtual category |

### ContentOverride

| Field | Type | Purpose |
|-------|------|---------|
| `item_key` | STRING PK | `{type}_{id}` e.g. `movie_12345` |
| `item_type` | STRING | `movie`, `series`, or `channel` |
| `display_name` | STRING | Renamed title |
| `hidden` | BOOLEAN | Exclude from responses |
| `target_category_id` | STRING | Category to move item into |
| `original_category_id` | STRING | Source category (saved for restore) |
| `sort_order` | INTEGER | Custom position within category |

Virtual categories have IDs prefixed `vcat_`. `vcat_*` is turned into the bare ID before any portal call.

---

## Migrations (inline in `initDB`)

**`alter: true` is never used, for any model.** Sequelize's SQLite `alter` rebuilds a table (rename to `_backup`, recreate, copy rows), which fails on FK-referenced rows and on tables with more than a trivial primary key or unique index, even when nothing needs changing. Plain `.sync({ alter: false })` creates a missing table and never rebuilds an existing one. **A new column on any existing model needs a manual `ALTER TABLE`, in `initDB()` via `ensureColumns()`** (and the Rust schema step, above): that is the only way to change an existing table.

Startup order in `initDB()`:

1. **`PRAGMA journal_mode=WAL` / `PRAGMA busy_timeout=5000`** — re-issued every startup (WAL persists in the file; re-setting is idempotent). WAL lets readers avoid blocking on writer locks. Each connection also sets `cache_size=-32768` (32 MB), `mmap_size=256 MB`, `synchronous=NORMAL`, `temp_store=MEMORY`.
2. **`user_progress` — fully hand-managed, not synced at all.** `UserProgress` declares its composite key via three separate `@PrimaryKey` decorators, and Sequelize's SQLite alter-via-rebuild throws on that shape (it derives a stray `UNIQUE` on `profileId` alone, which rejects a second progress row of the same profile). It is excluded from the per-model sync loop below entirely — `initDB()` runs a raw `CREATE TABLE IF NOT EXISTS` for it directly (dropping and recreating first, losing all watch history, only if an existing table is missing `profileId` — a genuinely old pre-migration shape). **Any future column added to `UserProgress` needs its own manual `ALTER TABLE` here, since `sync()` will never see this table again.**
3. **Indexes** — `idx_content_meta_enrichedAt`, `idx_content_meta_discover`, `idx_content_meta_groupKey`, `idx_content_meta_imdbId`, `idx_content_meta_type_tmdb`, a unique `(value, contentId)` index on each of `content_genres`/`content_countries`/`content_themes`, and the `people` / `title_people` indexes (all `CREATE ... IF NOT EXISTS`; missing ones caused full-table scans). Run before the sync loop below — even with `alter: false`, `sync()` still tries to (re)create each model's declared indexes, which throws "no such column" if a brand-new column (e.g. `isRepresentative`) doesn't exist in the real table yet.
4. **Per-model sync loop** — `for (const model of sequelize.models) model.sync({ alter: false })`, one model at a time (not a single `sequelize.sync()` call for everything) — a single call aborts entirely on the first model that throws, silently blocking every model queued after it. One bad table's quirk should never block every other table. `UserProgress` is explicitly skipped (see #2).
5. **`recomputeRepresentatives()`** — runs unconditionally every startup (cheap — two indexed queries), and also after every `enrichContentMeta()` cycle ([[skill-content-lifecycle]]). This one is genuinely ongoing, not a backfill: content keeps arriving continuously via the warm cycles, which shifts which row is the "best" representative per `groupKey` group, so it has to be recomputed whenever the underlying data changes rather than once.

**One-time backfills**: guard each with a `SystemConfig` marker row (or a `WHERE ... IS NULL` guard) so it is cheap to leave running until it is confirmed complete, then delete it from `initDB()`. Don't leave finished one-time migrations running forever.

### content_meta / Discover schema

`content_meta` holds the Discover fields (`groupKey`, `isRepresentative`, `trimmedName`, `portalCategoryId`, backdrops, `cast`, `director`, `overview`, ratings, details; columns added after the first version come from `ensureColumns()`). `isRepresentative` is also kept on `content_genres`/`content_countries`/`content_themes` (denormalized, see [[skill-discover]]'s Performance section). Indexes: step 3 above.

---

## Scheduled Cleanup (`runDbCleanup`, `src/server.ts`)

Separate from the startup migrations above: a recurring job (every 24 h, plus once at startup) that purges rows nothing else deletes. Behind the Rust front door Rust does it by the same ages, and refuses while the clock cannot be believed (`rust/crates/upkeep/src/cleanup.rs`; Node's job asks it over the control socket). Without the front door Node does it in `runDbCleanup`.

| Table | Rule |
|-------|------|
| `EpgCache` | Rows with `updatedAt` older than 7 days |
| `DeviceCode` | Rows with `expiresAt` in the past (abandoned pairings; a successful pairing deletes its own row) |
| `SecurityEvent` | Older than 30 days |
| `RefreshToken` | Expired or revoked rows |
| `StreamFailure` | `updatedAt` older than 30 days, except `autoHidden` ones — see [[skill-stream-failures]] |

Other nightly jobs ([[skill-storage]]): expired `content_cache` rows (`page-cache`), unused cast lists (`tidyPeople`), the image folder by size.

`XtreamCache` is **deliberately not purged by age**. Per-item detail rows (`series_info_*`) are written once and never rewritten, so their `expiresAt` freezes and any age rule eventually deletes rows still being read; `warmSeriesInfoCache()` ([[skill-xtream-provider]]) then rebuilds the whole series catalog, hours of re-fetching. A future clean-up must scope to list-cache keys (`vod_streams_*`/`series_list_*`) or track a real "last read" time.

Content removed by the provider (pruning `ContentMeta`, tags and `UserProgress`) is a separate mechanism: [[skill-content-lifecycle]].

---

## Key Files

- `src/db/index.ts` — Sequelize setup, model registration, `initDB()`, migrations
- `src/db/storageMigrations.ts` — one-time storage steps ([[skill-storage]])
- `rust/crates/base/src/schema.rs`, `rust/schema/schema.sql` — the schema Rust sets up before Node starts
- `src/server.ts` — `runDbCleanup()` (scheduled purges, see above)
- `src/models/` — All model files
- `SQLITE_DB_PATH` env var — override DB location (useful for Docker volumes)