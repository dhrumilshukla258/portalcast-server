import { inBackground } from "@/services/portalPace";
import { isTitleKey, refuseTitleWrite } from "@/content/titlesFromRust";
import { rememberEpisode } from "@/content/episodeIndex";
import zlib from "zlib";
import { promisify } from "util";
import { Op } from "sequelize";
import { XtreamCache } from "@/models/XtreamCache";
import { logger } from "@/infra/logger";
import { initialConfig, seriesFlag } from "@/config/server";
import { serverManager } from "@/serverManager";
import { readGenres, upsertGenre, deleteGenre, forgetGenres } from "@/infra/storage";
import { inHeavyTurn, patience } from "@/infra/heavyTurn";
import { activeSlot, profileKey } from "@/config/profileSlots";
import { ofOtherProfile } from "@/providers/profileIds";
import { discoverOnDemand, onHoldSweep } from "@/content/discoverHold";
import { forgetDoubt, mayGo } from "@/services/listDoubts";
import { askLists, isListKey, listsByRust, refuseListWrite } from "@/content/listsFromRust";

const TTL_MS = 24 * 60 * 60 * 1000;

// ── Stored form ──────────────────────────────────────────────────────────────
// Values over 2 KB (series with their episode lists, whole category lists) are stored
// zlib-compressed as a BLOB: measured 8x smaller for series, 4-5x for category lists.
// Smaller values stay plain JSON text (they barely compress). A row is read back by its
// type: a Buffer is compressed, a string is plain, so rows written before this read fine.
// Compression runs on libuv's thread pool, never on the request thread.
const COMPRESS_MIN = 2048;
const deflateAsync = promisify(zlib.deflate);
const inflateAsync = promisify(zlib.inflate);

export async function encodeCacheValue(raw: string): Promise<string | Buffer> {
  return raw.length >= COMPRESS_MIN ? deflateAsync(Buffer.from(raw, "utf8"), { level: 6 }) : raw;
}

export async function decodeCacheValue(v: string | Buffer | null | undefined): Promise<string> {
  if (v == null) return "";
  if (Buffer.isBuffer(v)) return (await inflateAsync(v)).toString("utf8");
  return String(v);
}

// ── In-process read cache ────────────────────────────────────────────────────
// Every xtreamCache.get/set round-trips SQLite plus a full JSON.parse/stringify of
// the value (categories can be thousands of items). This process is the only writer
// to the table, so a short-TTL in-memory cache of the raw JSON string is safe: it
// still parses fresh on every read (no shared mutable object references handed to
// callers — same behavior as before) but skips the DB hit and read query entirely
// for anything requested again within the window. Bursts of near-simultaneous reads
// of the same key (multiple genres in a listing, several users browsing the same
// category) are the common case this targets.
//
// Speed plan step 6: every write goes through this module (set/setDeferred/delete update the
// memory copy; the two raw writers either clear it, clearXtreamMem, or are read elsewhere), so
// the copy stays correct and can live 30 min instead of 30 s. Bounded by size, not by count:
// 3,000 entries could be 3,000 tiny rows or a few huge series lists. Least recently used goes first.
const MEM_TTL_MS = 30 * 60 * 1000;
const MEM_MAX_CHARS = 32 * 1024 * 1024; // ~32-64 MB (non-Latin text takes 2 bytes a character)
// Behind the front door, which reads the lists itself (content/discoverHold.ts), a quarter of it. A
// single list may then take half: a large category is several million characters.
const MEM_MAX_CHARS_ON_DEMAND = 8 * 1024 * 1024;
const memLimits = () => (discoverOnDemand()
  ? { total: MEM_MAX_CHARS_ON_DEMAND, one: MEM_MAX_CHARS_ON_DEMAND / 2 }
  : { total: MEM_MAX_CHARS, one: MEM_MAX_CHARS / 4 });
let memChars = 0;
const memRaw = new Map<string, { value: string; expiresAt: Date; cachedAt: number }>();

function memGet(key: string): { value: string; expiresAt: Date } | undefined {
  const queued = pendingWrites.get(key);
  if (queued) return queued;
  const entry = memRaw.get(key);
  if (!entry) return undefined;
  if (entry.cachedAt + MEM_TTL_MS < Date.now()) {
    memDelete(key);
    return undefined;
  }
  memRaw.delete(key); // most recently used moves to the end
  memRaw.set(key, entry);
  return entry;
}

function memSet(key: string, value: string, expiresAt: Date): void {
  memDelete(key);
  const limit = memLimits();
  if (value.length > limit.one) return; // one giant list never empties the whole tier
  memRaw.set(key, { value, expiresAt, cachedAt: Date.now() });
  memChars += value.length;
  memTrim(limit.total);
}

function memTrim(max: number): void {
  while (memChars > max) {
    const oldestKey = memRaw.keys().next().value;
    if (oldestKey === undefined) break;
    memDelete(oldestKey);
  }
}

function memDelete(key: string): void {
  const entry = memRaw.get(key);
  if (!entry) return;
  memChars -= entry.value.length;
  memRaw.delete(key);
}

// Held on demand: an entry past its time goes then, not when its key is next asked for.
onHoldSweep((now) => {
  for (const [key, e] of memRaw) if (e.cachedAt + MEM_TTL_MS < now) memDelete(key);
  memTrim(memLimits().total);
});
/** Characters of list text held (tests). */
export const xtreamMemChars = (): number => memChars;

// ── Write-behind queue for fire-and-forget per-item rows ─────────────────────
// A catalog warm stores two small rows per movie (vod_info_*, vod_cmd_*) and two per episode
// (ep_info_*, ep_cmd_*) without awaiting them. Issued as individual upserts that is one SQLite
// transaction (and WAL sync) each — measured ~300 rows/s, i.e. ~10 min for an 85k-movie
// catalog, during which every other query of the app queues behind them. setDeferred() buffers
// them and writes multi-row upserts instead (WRITE_BATCH rows per statement). Queued values are
// visible to get()/getMany() immediately via memGet().
const pendingWrites = new Map<string, { value: string; expiresAt: Date }>();
const WRITE_BATCH = 300; // 3 bound params per row: stays under SQLite's historical 999 limit
let flushing: Promise<void> | null = null;

function scheduleFlush(): void {
  if (flushing) return;
  flushing = (async () => {
    await new Promise((r) => setImmediate(r)); // let the caller's loop enqueue its whole batch first
    while (pendingWrites.size > 0) {
      const rows: { key: string; value: string; expiresAt: Date }[] = [];
      for (const [key, v] of pendingWrites) {
        rows.push({ key, value: v.value, expiresAt: v.expiresAt });
        if (rows.length >= WRITE_BATCH) break;
      }
      for (const r of rows) pendingWrites.delete(r.key);
      try {
        const stored = await Promise.all(rows.map(async (r) => ({ key: r.key, value: await encodeCacheValue(r.value), expiresAt: r.expiresAt })));
        await XtreamCache.bulkCreate(stored, { updateOnDuplicate: ["value", "expiresAt"] });
        for (const r of rows) memSet(r.key, r.value, r.expiresAt);
      } catch (e: any) {
        logger.error(`[XtreamCache] deferred write of ${rows.length} rows failed: ${e?.message ?? e}`);
      }
    }
  })().finally(() => {
    flushing = null;
    if (pendingWrites.size > 0) scheduleFlush();
  });
}

// Per-key write version, bumped on every set/delete (and for all keys by clearXtreamMem), so
// in-memory views built from cached lists (content/catalogUnion.ts) can tell in O(1) whether
// a key changed since they were built. Process-local; starts at 0 for every key.
const keyVersion = new Map<string, number>();
let versionEpoch = 0;
const bumpVersion = (key: string) => keyVersion.set(key, (keyVersion.get(key) ?? 0) + 1);

export function xtreamCacheKeyVersion(key: string): string {
  return `${versionEpoch}.${keyVersion.get(key) ?? 0}`;
}

/** For writers that bypass xtreamCache (raw XtreamCache.destroy): drop the read cache and invalidate all versions. */
export function clearXtreamMem(): void {
  memRaw.clear();
  memChars = 0;
  pendingWrites.clear();
  versionEpoch++;
}

/** The front door wrote these keys (content/listsFromRust.ts): the next read is from the table, and views built from them are old. */
export function forgetLists(keys: string[]): void {
  for (const key of keys) {
    pendingWrites.delete(key);
    memDelete(key);
    bumpVersion(key);
    if (key.startsWith("portal_series_source")) invalidateSeriesSourceCache();
  }
}

const refreshingInRust = new Set<string>();
/** The front door looks for what is new in a list that is older than a day; the list itself, which can be 25 MB, is
 *  read here already. Once it was looked for the next read is from the table, where its new time is; while the provider is
 *  away the copy here stays, and is not unpacked for every open. */
function refreshInRust(series: boolean, categoryId: string): void {
  const key = `${series ? "series_list_" : "vod_streams_"}${categoryId}`;
  if (refreshingInRust.has(key)) return;
  refreshingInRust.add(key);
  askLists("refresh", { series, id: categoryId })
    .then((isRead) => { if (isRead === true) memDelete(key); })
    .catch((e: any) => logger.warn(`[XtreamCache] ${key} is not refreshed: ${e?.message ?? e}`))
    .finally(() => refreshingInRust.delete(key));
}

/** A category nobody has opened yet, from the front door. */
async function categoryFromRust(series: boolean, categoryId: string): Promise<any[]> {
  const list = await askLists("category", { series, id: categoryId });
  forgetLists([`${series ? "series_list_" : "vod_streams_"}${categoryId}`]);
  return list;
}

/** An error for a key that is the front door's to write. */
function refuseWrite(key: string): void {
  if (isListKey(key)) refuseListWrite(key);
  if (isTitleKey(key)) refuseTitleWrite(key);
}

/** The front door wrote keys of titles: their copies here go. */
export function forgetTitleKeys(): void {
  for (const key of [...memRaw.keys()]) if (isTitleKey(key)) { memDelete(key); bumpVersion(key); }
}

export const xtreamCache = {
  async get<T>(key: string): Promise<T | undefined> {
    const hit = memGet(key);
    if (hit) {
      try {
        return JSON.parse(hit.value) as T;
      } catch {
        return undefined;
      }
    }
    const row = await XtreamCache.findOne({ where: { key } });
    if (!row) return undefined;
    let raw: string;
    try {
      raw = await decodeCacheValue(row.value);
    } catch {
      return undefined;
    }
    memSet(key, raw, row.expiresAt);
    try {
      return JSON.parse(raw) as T;
    } catch {
      return undefined;
    }
  },

  // Batched read for N lookups in a single round trip — use in place of N individual
  // `get()` calls in a loop/Promise.all (e.g. enriching a page of catalog items).
  async getMany<T>(keys: string[]): Promise<Map<string, T>> {
    const result = new Map<string, T>();
    if (keys.length === 0) return result;

    const misses: string[] = [];
    for (const key of keys) {
      const hit = memGet(key);
      if (!hit) { misses.push(key); continue; }
      try {
        result.set(key, JSON.parse(hit.value) as T);
      } catch {
        // skip unparsable entries, same as get()
      }
    }
    if (misses.length === 0) return result;

    const rows = await XtreamCache.findAll({ where: { key: { [Op.in]: misses } } });
    for (const row of rows) {
      try {
        const raw = await decodeCacheValue(row.value);
        memSet(row.key, raw, row.expiresAt);
        result.set(row.key, JSON.parse(raw) as T);
      } catch {
        // skip unreadable or unparsable entries, same as get()
      }
    }
    return result;
  },

  async getWithStaleness<T>(key: string): Promise<{ value: T | undefined; isStale: boolean }> {
    const hit = memGet(key);
    if (hit) {
      const isStale = hit.expiresAt < new Date();
      try {
        return { value: JSON.parse(hit.value) as T, isStale };
      } catch {
        return { value: undefined, isStale: true };
      }
    }
    const row = await XtreamCache.findOne({ where: { key } });
    if (!row) return { value: undefined, isStale: true };
    const isStale = row.expiresAt < new Date();
    try {
      const raw = await decodeCacheValue(row.value);
      memSet(key, raw, row.expiresAt);
      return { value: JSON.parse(raw) as T, isStale };
    } catch {
      return { value: undefined, isStale: true };
    }
  },

  /** Fire-and-forget set, batched with other deferred writes (see pendingWrites above). */
  setDeferred(key: string, value: any): void {
    refuseWrite(key);
    pendingWrites.set(key, { value: JSON.stringify(value), expiresAt: new Date(Date.now() + TTL_MS) });
    bumpVersion(key);
    scheduleFlush();
  },

  async set(key: string, value: any): Promise<void> {
    refuseWrite(key);
    const hadPending = pendingWrites.delete(key);
    const expiresAt = new Date(Date.now() + TTL_MS);
    const raw = JSON.stringify(value);
    // The same value again (a refresh that found nothing new, extending the expiry): views
    // built from it stay valid, so the key's version stays. Only when the last value is known
    // for sure: none was waiting to be written and the memory copy is this one.
    const same = !hadPending && memRaw.get(key)?.value === raw;
    await XtreamCache.upsert({ key, value: await encodeCacheValue(raw), expiresAt });
    memSet(key, raw, expiresAt);
    if (!same) bumpVersion(key);
  },

  async delete(key: string): Promise<void> {
    refuseWrite(key);
    pendingWrites.delete(key);
    memDelete(key);
    await XtreamCache.destroy({ where: { key } });
    bumpVersion(key);
  },
};

// `portal_series_source` almost never changes at runtime (it's set once when the provider's
// series mode is detected) but was being re-fetched from SQLite + JSON.parse'd on every single
// VOD/series request. Memoize it for a short window so bursts of requests share one DB read,
// while still picking up a change (e.g. provider switch) within a few seconds.
const SERIES_SOURCE_TTL_MS = 10 * 60_000; // writers call invalidateSeriesSourceCache()
let seriesSourceCache: { value: boolean; expiresAt: number; slot: number } | undefined;

/** Call after writing portal_series_source, so a warm started right after sees the new value. */
export function invalidateSeriesSourceCache(): void {
  seriesSourceCache = undefined;
}

export async function isNativeSeriesSource(): Promise<boolean> {
  const slot = activeSlot(); // each profile's portal has its own mode
  if (seriesSourceCache && seriesSourceCache.expiresAt > Date.now() && seriesSourceCache.slot === slot) {
    return seriesSourceCache.value;
  }
  const sourceRow = await XtreamCache.findOne({ where: { key: profileKey("portal_series_source", slot) } });
  const value = sourceRow ? JSON.parse(await decodeCacheValue(sourceRow.value)) === "native" : false;
  seriesSourceCache = { value, expiresAt: Date.now() + SERIES_SOURCE_TTL_MS, slot };
  return value;
}

// Stores the REAL upstream URL — this is our own persisted cache, never sent
// to a client directly. Every place that serves this back out converts it to
// a same-origin proxied URL per-request (mapChannel/enrichArtworkFromTmdb/
// Discover all convert at serve time rather than at write time), so there's
// nothing to backfill/migrate if this logic ever changes again, and no
// legacy-shaped rows to worry about.
export function buildIconUrl(uri: string | undefined): string {
  if (!uri) return "";
  if (uri.startsWith("http")) return uri;
  const proto = initialConfig.https ? "https" : "http";
  return `${proto}://${initialConfig.hostname}:${initialConfig.port}${uri}`;
}

export async function fetchAllPages(
  fetcher: (page: number) => Promise<any[]>,
  startPage = 1,
): Promise<any[]> {
  const all: any[] = [];
  let page = startPage;
  while (true) {
    const items = await fetcher(page);
    if (items.length === 0) break;
    all.push(...items);
    page++;
  }
  return all;
}

// Fetch pages until a known item is encountered; returns only the new items.
/** A film category's page as the films are read. Where series are apart, a flagged item among the films is left
 *  alone: its number is no series of this portal's, and a page of only such ends the reading. */
const filmsOnly = (items: any[], isNativeSeries: boolean): any[] =>
  isNativeSeries ? items.filter((i) => i[seriesFlag()] != 1) : items;

async function fetchUntilKnown(
  fetcher: (page: number) => Promise<any[]>,
  isKnown: (item: any) => boolean,
): Promise<any[]> {
  const newItems: any[] = [];
  let page = 1;
  while (true) {
    const items = await fetcher(page);
    if (items.length === 0) break;
    newItems.push(...items.filter((item) => !isKnown(item)));
    if (items.some((item) => isKnown(item))) break;
    page++;
  }
  return newItems;
}

/** The front door keeps the lists: it starts the work, and says itself what changed. false: nothing is known to be new yet. */
async function startInRust(task: "films" | "series" | "info" | "catch_up"): Promise<boolean> {
  await askLists("run", { task });
  return false;
}

let seriesWarmRunning = false;
let vodWarmRunning    = false;

function toUnixAdded(added: any): string {
  if (!added) return "";
  const n = Number(added);
  if (!isNaN(n) && n > 1000000000) return String(n);
  const d = new Date(added);
  return isNaN(d.getTime()) ? "" : String(Math.floor(d.getTime() / 1000));
}

/**
 * A Unix time in `time`: the Xtream adapter (providers/xtream-client.ts) puts the panel's
 * added / last_modified there. On Stalker portals `time` is a duration in minutes, which is
 * never mistaken for a date (anything before 2001 is not one).
 */
function unixTime(t: any): string {
  const n = Number(t);
  return Number.isFinite(n) && n > 1_000_000_000 ? String(Math.floor(n)) : "";
}

export function mapVodItem(m: any, num: number, categoryId: string | number): any {
  const added = toUnixAdded(m.added || unixTime(m.time));
  // No per-movie rows any more (vod_info_*, vod_cmd_*, ~30,000 of them): nothing read
  // vod_cmd_* since the Xtream emulation went, and vod_info_*'s two uses (stream label,
  // broken-stream check) read the in-memory catalog (content/catalog/all.ts allItem).
  return {
    num,
    name:                m.name,
    stream_type:         "movie",
    stream_id:           parseInt(m.id),
    stream_icon:         buildIconUrl(m.screenshot_uri),
    rating:              m.rating_imdb || 0,
    year:                m.year || "",
    added,
    category_id:         String(categoryId),
    container_extension: "m3u8",
    custom_sid:          "",
    direct_source:       "",
    // Portal-native fields the Xtream protocol doesn't use, but the web UI does — this
    // cache entry is shared by both consumers, so keep them alongside the Xtream shape.
    screenshot_uri:      m.screenshot_uri || "",
    description:         m.description || "",
    actors:              m.actors || "",
    director:            m.director || "",
    genres_str:          m.genres_str || "",
    rating_imdb:         m.rating_imdb,
    rating_mpaa:         m.rating_mpaa || "",
    age:                 m.age || "",
    country:             m.country || "",
    duration:            m.duration,
  };
}

function mapSeriesItem(s: any, num: number, categoryId: string | number): any {
  return {
    num,
    name:             s.name,
    series_id:        parseInt(s.id),
    cover:            buildIconUrl(s.screenshot_uri),
    plot:             s.description || "",
    cast:             s.actors || "",
    director:         s.director || "",
    genre:            s.genres_str || "",
    releaseDate:      s.year || "",
    last_modified:    s.added || unixTime(s.time) || "",
    rating:           s.rating_imdb || 0,
    category_id:      String(categoryId),
    youtube_trailer:  "",
    episode_run_time: "",
    backdrop_path:    [],
    // Portal-native fields the Xtream protocol doesn't use, but the web UI does — this
    // cache entry is shared by both consumers, so keep them alongside the Xtream shape.
    screenshot_uri:   s.screenshot_uri || "",
    description:      s.description || "",
    actors:           s.actors || "",
    genres_str:       s.genres_str || "",
    rating_imdb:      s.rating_imdb,
    rating_mpaa:      s.rating_mpaa || "",
    age:              s.age || "",
    country:          s.country || "",
  };
}

// Concurrent calls for the same category (e.g. a double-fired category click,
// or the web UI and a warm cycle overlapping) previously each independently
// read the same stale cache snapshot, fetched, merged, and wrote back — a
// classic read-modify-write race where whichever write lands last silently
// wins, discarding or duplicating whatever the other one computed. Dedupe by
// categoryId so only one refresh per category is ever in flight at a time.
const vodRefreshInFlight = new Map<string, Promise<any[]>>();
const seriesRefreshInFlight = new Map<string, Promise<any[]>>();

// Shared by both the Xtream player API (get_vod_streams) and the web UI (/api/v2/movies)
// so both surfaces see identical staleness/refresh behavior instead of diverging.
export async function getOrRefreshVodStreams(categoryId: string): Promise<any[]> {
  const pending = vodRefreshInFlight.get(categoryId);
  if (pending) return pending;
  const promise = getOrRefreshVodStreamsInner(categoryId).finally(() => {
    vodRefreshInFlight.delete(categoryId);
  });
  vodRefreshInFlight.set(categoryId, promise);
  return promise;
}

// Stale-cache refresh used to run synchronously in the request path, blocking the
// response on an upstream provider round-trip once per category per TTL window (24h).
// The warm/catchup background jobs already keep content fresh on their own schedule,
// so a stale read here is rare and the freshest-possible response isn't worth making
// every unlucky first-request-of-the-day wait on the provider. Serve the stale cache
// immediately and refresh it in the background instead; the next request picks up the
// updated result. Deduped separately from vodRefreshInFlight (which only covers the
// cache-miss path) so concurrent stale reads don't each kick off their own refresh.
const vodBackgroundRefreshing = new Set<string>();
const seriesBackgroundRefreshing = new Set<string>();

function refreshVodStreamsInBackground(categoryId: string, cached: any[]): void {
  if (vodBackgroundRefreshing.has(categoryId)) return;
  vodBackgroundRefreshing.add(categoryId);
  const cacheKey = `vod_streams_${categoryId}`;
  (async () => {
    const provider = serverManager.getProvider();
    const existingMovieIds = new Set(cached.map((m: any) => String(m.stream_id)));
    // Where the portal keeps its series apart, their numbers are no films' (also in the warm-ups below).
    const isNativeSeries = await isNativeSeriesSource();
    const existingSeries = isNativeSeries ? null : await xtreamCache.get<any[]>(`series_list_${categoryId}`);
    const existingSeriesIds = new Set((existingSeries || []).map((s: any) => String(s.series_id)));
    const newRaw = await fetchUntilKnown(
      async (page) => {
        const res = await provider.getMovies({ category: categoryId, page });
        return filmsOnly(res?.js?.data || [], isNativeSeries);
      },
      (item) => existingMovieIds.has(String(item.id)) || existingSeriesIds.has(String(item.id)),
    );
    const newItems = newRaw.filter((i: any) => i[seriesFlag()] != 1);
    if (newItems.length === 0) {
      await xtreamCache.set(cacheKey, cached);
      return;
    }
    const result = [
      ...newItems.map((m, idx) => mapVodItem(m, idx + 1, categoryId)),
      ...cached.map((m: any, idx: number) => ({ ...m, num: newItems.length + idx + 1 })),
    ];
    await xtreamCache.set(cacheKey, result);
  })()
    .catch((e: any) => logger.error(`[XtreamCache] Background refresh failed for ${cacheKey}: ${e.message}`))
    .finally(() => vodBackgroundRefreshing.delete(categoryId));
}

async function getOrRefreshVodStreamsInner(categoryId: string): Promise<any[]> {
  const provider = serverManager.getProvider();
  const cacheKey = `vod_streams_${categoryId}`;
  const { value: cached, isStale } = await xtreamCache.getWithStaleness<any[]>(cacheKey);

  if (cached && !isStale) return cached;
  if (listsByRust()) {
    if (!cached) return categoryFromRust(false, categoryId);
    refreshInRust(false, categoryId);
    return cached;
  }

  if (cached) {
    refreshVodStreamsInBackground(categoryId, cached);
    return cached;
  }

  // Cache miss — full fetch
  const allRawVod = await fetchAllPages(async (page) => {
    const res = await provider.getMovies({ category: categoryId, page });
    return res?.js?.data || [];
  });
  if (allRawVod.length === 0) return [];
  const vodItems = allRawVod.filter((i: any) => i[seriesFlag()] != 1);
  const result = vodItems.map((m, idx) => mapVodItem(m, idx + 1, categoryId));
  await xtreamCache.set(cacheKey, result);
  return result;
}

export async function getOrRefreshSeriesList(categoryId: string): Promise<any[]> {
  const pending = seriesRefreshInFlight.get(categoryId);
  if (pending) return pending;
  const promise = getOrRefreshSeriesListInner(categoryId).finally(() => {
    seriesRefreshInFlight.delete(categoryId);
  });
  seriesRefreshInFlight.set(categoryId, promise);
  return promise;
}

function refreshSeriesListInBackground(categoryId: string, cached: any[], isNativeSeries: boolean): void {
  if (seriesBackgroundRefreshing.has(categoryId)) return;
  seriesBackgroundRefreshing.add(categoryId);
  const cacheKey = `series_list_${categoryId}`;
  (async () => {
    const provider = serverManager.getProvider();
    const existingSeriesIds = new Set(cached.map((s: any) => String(s.series_id)));
    const existingMovies = isNativeSeries ? null : await xtreamCache.get<any[]>(`vod_streams_${categoryId}`);
    const existingMovieIds = new Set((existingMovies || []).map((m: any) => String(m.stream_id)));
    const newRaw = await fetchUntilKnown(
      async (page) => {
        const res = isNativeSeries
          ? await provider.getSeries({ category: categoryId, page })
          : await provider.getMovies({ category: categoryId, page });
        return res?.js?.data || [];
      },
      (item) => existingSeriesIds.has(String(item.id)) || existingMovieIds.has(String(item.id)),
    );
    const newItems = isNativeSeries ? newRaw : newRaw.filter((i: any) => i[seriesFlag()] == 1);
    if (newItems.length === 0) {
      await xtreamCache.set(cacheKey, cached);
      return;
    }
    const result = [
      ...newItems.map((s, idx) => mapSeriesItem(s, idx + 1, categoryId)),
      ...cached.map((s: any, idx: number) => ({ ...s, num: newItems.length + idx + 1 })),
    ];
    await xtreamCache.set(cacheKey, result);
  })()
    .catch((e: any) => logger.error(`[XtreamCache] Background refresh failed for ${cacheKey}: ${e.message}`))
    .finally(() => seriesBackgroundRefreshing.delete(categoryId));
}

async function getOrRefreshSeriesListInner(categoryId: string): Promise<any[]> {
  const provider = serverManager.getProvider();
  const cacheKey = `series_list_${categoryId}`;
  const { value: cached, isStale } = await xtreamCache.getWithStaleness<any[]>(cacheKey);
  const isNativeSeries = await isNativeSeriesSource();

  if (cached && !isStale) return cached;
  if (listsByRust()) {
    if (!cached) return categoryFromRust(true, categoryId);
    refreshInRust(true, categoryId);
    return cached;
  }

  if (cached) {
    refreshSeriesListInBackground(categoryId, cached, isNativeSeries);
    return cached;
  }

  // Cache miss — full fetch
  let allRaw: any[];
  let seriesItems: any[];
  if (isNativeSeries) {
    allRaw = await fetchAllPages(async (page) => {
      const res = await provider.getSeries({ category: categoryId, page });
      return res?.js?.data || [];
    });
    seriesItems = allRaw;
  } else {
    allRaw = await fetchAllPages(async (page) => {
      const res = await provider.getMovies({ category: categoryId, page });
      return res?.js?.data || [];
    });
    seriesItems = allRaw.filter((i: any) => i[seriesFlag()] == 1);
  }
  if (allRaw.length === 0) return [];
  const result = seriesItems.map((s, idx) => mapSeriesItem(s, idx + 1, categoryId));
  await xtreamCache.set(cacheKey, result);
  return result;
}

// Portal requests go through the background queue (services/portalPace.ts).
export function warmSeriesCache(): Promise<boolean> {
  if (listsByRust()) return startInRust("series");
  return inBackground(() => warmSeriesCacheNow());
}

async function warmSeriesCacheNow(): Promise<boolean> {
  if (seriesWarmRunning) { logger.info("[XtreamSeries] Warm already running, skipping"); return false; }
  seriesWarmRunning = true;
  let newContentFound = false;
  try {
    const isNativeSeries = await isNativeSeriesSource();
    const genres = await readGenres("series");
    const provider = serverManager.getProvider();

    const pass = patience();
    for (const genre of genres) {
      if (!genre.id || genre.id === "*") continue;
      await inHeavyTurn(`the series of category ${genre.id}`, async () => {
        const cacheKey = `series_list_${genre.id}`;
        try {
          const existing = await xtreamCache.get<any[]>(cacheKey) || [];
          const existingSeriesIds = new Set(existing.map((s: any) => String(s.series_id)));
          const cachedMovies = isNativeSeries ? [] : (await xtreamCache.get<any[]>(`vod_streams_${genre.id}`)) || [];
          const existingMovieIds = new Set(cachedMovies.map((m: any) => String(m.stream_id)));
          const isKnown = (item: any) =>
            existingSeriesIds.has(String(item.id)) || existingMovieIds.has(String(item.id));

          const newRaw = await fetchUntilKnown(
            async (page) => {
              const res = isNativeSeries
                ? await provider.getSeries({ category: genre.id, page })
                : await provider.getMovies({ category: genre.id, page });
              return res?.js?.data || [];
            },
            isKnown,
          );
          const newSeries = isNativeSeries ? newRaw : newRaw.filter((i: any) => i[seriesFlag()] == 1);
          const newMovies = isNativeSeries ? [] : newRaw.filter((i: any) => i[seriesFlag()] != 1);

          if (newSeries.length === 0 && newMovies.length === 0) {
            if (!isNativeSeries && cachedMovies.length > 0) {
              await upsertGenre(genre, "movie"); // keep genre registered
            }
            if (existing.length > 0) await xtreamCache.set(cacheKey, existing);
            logger.info(`[XtreamSeries] ${cacheKey}: up to date, skipping`);
            return;
          }

          if (newSeries.length > 0) {
            newContentFound = true;
            const result = [
              ...newSeries.map((s, idx) => mapSeriesItem(s, idx + 1, genre.id)),
              ...existing.map((s: any, idx: number) => ({ ...s, num: newSeries.length + idx + 1 })),
            ];
            await xtreamCache.set(cacheKey, result);
            logger.info(`[XtreamSeries] ${cacheKey}: ${existing.length === 0 ? "warmed" : "added"} ${newSeries.length} series (total=${result.length})`);
          }

          if (newMovies.length > 0) {
            newContentFound = true;
            const vodKey = `vod_streams_${genre.id}`;
            const result = [
              ...newMovies.map((m, idx) => mapVodItem(m, idx + 1, genre.id)),
              ...cachedMovies.map((m: any, idx: number) => ({ ...m, num: newMovies.length + idx + 1 })),
            ];
            await xtreamCache.set(vodKey, result);
            logger.info(`[XtreamSeries] ${vodKey}: ${cachedMovies.length === 0 ? "warmed" : "added"} ${newMovies.length} movies (total=${result.length})`);
            // Category has movies — register it in movie genres so it's visible in the VOD section
            if (!isNativeSeries) await upsertGenre(genre, "movie");

          }

        } catch (e: any) {
          logger.error(`[XtreamSeries] Failed to warm ${cacheKey}: ${e.message}`);
        }
      }, { pass });
    }

  } finally {
    seriesWarmRunning = false;
  }
  return newContentFound;
}

// Portal requests go through the background queue (services/portalPace.ts).
export function warmSeriesInfoCache(): Promise<void> {
  if (listsByRust()) return startInRust("info").then(() => undefined);
  return inBackground(() => warmSeriesInfoCacheNow());
}

/**
 * Reads one series' seasons and episodes from the portal and stores them as series_info_<id>
 * (the warm-up below; content/episodeWatch.ts for the series people watch). The caller paces
 * the calls; the seasons are read 300 ms apart.
 */
export async function fetchSeriesInfo(seriesId: number): Promise<any> {
  if (listsByRust()) {
    const info = await askLists("series-info", { id: seriesId });
    forgetLists([`series_info_${seriesId}`]);
    return info;
  }
  const provider = serverManager.getProvider();
  const cacheKey = `series_info_${seriesId}`;
  const seasonsData = await provider.getMovies({ category: "*", page: 1, movieId: seriesId });
  const allItems = (seasonsData?.js?.data || []) as any[];
  let seasons = allItems.filter((s: any) => s.is_season);
  // Fallback: portal may not set is_season — detect by season_number/season_name
  if (seasons.length === 0) {
    const candidates = allItems.filter((s: any) => !s.is_episode && s.id);
    seasons = candidates.filter((s: any) => s.season_number || s.season_name);
  }
  const seriesItem = allItems.find((i: any) => i[seriesFlag()]) || allItems[0];

  logger.info(`[XtreamSeriesInfo] ${cacheKey}: ${allItems.length} items, ${seasons.length} seasons (first keys: ${allItems[0] ? Object.keys(allItems[0]).slice(0, 8).join(",") : "none"})`);

  const episodesMap: Record<string, any[]> = {};
  let totalEpInfo = 0;

  for (const season of seasons) {
    await new Promise((r) => setTimeout(r, 300));
    const seasonNum = String(season.season_number || "1");
    const seasonIdInt = parseInt(season.id);
    let allEps = await fetchAllPages(async (page) => {
      const r = await provider.getMovies({ category: "*", page, movieId: seriesId, seasonId: seasonIdInt });
      return r?.js?.data || [];
    });
    // Fallback: some portals store episodes under type:"series" not type:"vod"
    if (allEps.length === 0) {
      allEps = await fetchAllPages(async (page) => {
        const r = await provider.getSeries({ category: "*", page, movieId: seriesId, seasonId: seasonIdInt });
        return r?.js?.data || [];
      });
    }
    const episodes = allEps.filter((e: any) => e.is_episode);
    // Fallback: portal may not set is_episode flag — use all returned items
    const effectiveEps = episodes.length > 0 ? episodes : allEps;
    logger.info(`[XtreamSeriesInfo] ${cacheKey} season ${seasonNum} (id=${season.id}): ${allEps.length} raw items, ${effectiveEps.length} effective eps`);

    episodesMap[seasonNum] = effectiveEps.map((ep: any, idx: number) => {
      const epNum = parseInt(String(ep.series_number || (idx + 1)));
      // Episode id -> series, in the compact episode_index table (content/episodeIndex.ts).
      rememberEpisode(ep.id, seriesId, epNum);
      totalEpInfo++;
      return {
        id:                  ep.id,
        episode_num:         epNum,
        title:               ep.name || `Episode ${epNum}`,
        container_extension: "m3u8",
        info: {
          season:        parseInt(seasonNum),
          plot:          "",
          duration_secs: 0,
          rating:        0,
          movie_image:   "",
          releasedate:   ep.date_add || "",
        },
        direct_source: "",
      };
    });
  }

  const result = {
    info: {
      name:             seriesItem?.name || "",
      cover:            buildIconUrl(seriesItem?.screenshot_uri),
      plot:             seriesItem?.description || "",
      cast:             seriesItem?.actors || "",
      director:         seriesItem?.director || "",
      genre:            seriesItem?.genres_str || "",
      releaseDate:      seriesItem?.year || "",
      rating:           seriesItem?.rating_imdb || 0,
      backdrop_path:    [],
      youtube_trailer:  "",
      episode_run_time: "",
      category_id:      seriesItem?.category_id || "0",
    },
    episodes: episodesMap,
    seasons: seasons.map((s: any) => ({
      air_date:      s.date_add || "",
      episode_count: parseInt(s.season_series || 0),
      id:            parseInt(s.id),
      name:          s.season_name || `Season ${s.season_number}`,
      overview:      "",
      season_number: parseInt(s.season_number || 1),
      cover:         "",
      cover_big:     "",
    })),
  };

  // An answer without anything in it says nothing about the series, and one without episodes takes none away
  // (as rust/crates/lists/src/list_warm.rs series_info).
  if (totalEpInfo === 0 && (allItems.length === 0 || hasEpisodes(await xtreamCache.get<any>(cacheKey)))) {
    logger.warn(`[XtreamSeriesInfo] ${cacheKey}: no episodes in the answer, not stored`);
    return result;
  }
  await xtreamCache.set(cacheKey, result);
  logger.info(`[XtreamSeriesInfo] Warmed ${cacheKey}: ${totalEpInfo} episodes indexed`);
  return result;
}

const hasEpisodes = (info: any): boolean => Object.values(info?.episodes || {}).some((eps: any) => eps?.length > 0);

async function warmSeriesInfoCacheNow(): Promise<void> {
  const genres = await readGenres("series");
  const seen = new Set<number>();

  for (const genre of genres) {
    if (!genre.id || genre.id === "*") continue;
    // Only the ids: the list is large, and its series can take hours.
    const seriesIds = (await xtreamCache.get<any[]>(`series_list_${genre.id}`))?.map((s) => s.series_id as number);
    if (!seriesIds) continue;

    for (const seriesId of seriesIds) {
      if (!seriesId || seen.has(seriesId)) continue;
      seen.add(seriesId);

      const cacheKey = `series_info_${seriesId}`;
      const existing = await XtreamCache.findOne({ where: { key: cacheKey } });
      if (existing) {
        try {
          const data = JSON.parse(await decodeCacheValue(existing.value));
          const hasContent = (data?.seasons?.length > 0) && hasEpisodes(data);
          if (hasContent) continue;
        } catch { continue; }
      }

      try {
        // Throttle to avoid 429 from portal
        await new Promise((r) => setTimeout(r, 500));

        await fetchSeriesInfo(seriesId);
      } catch (e: any) {
        logger.error(`[XtreamSeriesInfo] Failed ${cacheKey}: ${e.message}`);
      }
    }
  }
}

let catchupRunning = false;

export interface CatchupScanOptions {
  // Scopes the scan to just these genre ids instead of the whole catalog —
  // used by the daily rotating stale-content sweep (metaEnrichment.ts) so it
  // only pays for a handful of categories per run, not a full-catalog pass.
  // Omit (the manual /api/v2/catchup-scan endpoint's usage) to scan everything.
  genreIds?: string[];
  // Called for every id this scan confirms is no longer on the portal, before
  // it's dropped from the XtreamCache list. catchupScan itself only
  // reconciles that list cache — it has no notion of ContentMeta/Discover
  // tags/UserProgress, so without this callback a "removed" id here would
  // still leave orphaned metadata/Continue-Watching rows behind. Awaited
  // sequentially per removal, same throttle-friendly shape as the rest of
  // this file.
  onRemoved?: (contentId: string, categoryId: string) => Promise<void> | void;
  // Optional pause between each genre's reconcile call — the manual full-scan
  // endpoint has run throttle-free since it existed, so this defaults to 0
  // there; the daily rotating sweep passes a real value since even 5
  // categories a day is worth pacing.
  throttleMs?: number;
}

// Returns whether the scan actually ran (false = skipped because another
// scan was already in progress) — callers that track external state keyed
// to "this scan happened" (e.g. the rotating sweep's cursor) need to know
// the difference between "ran and found nothing to change" and "didn't run
// at all," since silently treating a skip as a completed pass would advance
// past categories that were never actually checked.
// Portal requests go through the background queue (services/portalPace.ts).
export function catchupScan(options: CatchupScanOptions = {}): Promise<boolean> {
  if (listsByRust()) return startInRust("catch_up");
  return inBackground(() => catchupScanNow(options));
}

async function catchupScanNow(options: CatchupScanOptions = {}): Promise<boolean> {
  const { genreIds, onRemoved, throttleMs = 0 } = options;
  const genreFilter = genreIds ? new Set(genreIds.map(String)) : null;
  if (catchupRunning) { logger.info("[Catchup] Already running, skipping"); return false; }
  catchupRunning = true;
  try {
    const provider = serverManager.getProvider();
    const isNativeSeries = await isNativeSeriesSource();

    // A page that came back empty before the end: what is missing from it is not gone.
    const incomplete = (key: string, read: number, total: number) => logger.warn(`[Catchup] ${key}: only ${read} of ${total} could be read, nothing removed`);

    // ── Helper: reconcile a mixed movie+series category from getMovies() ────────
    // Each gives "doubted" when titles are missing that stay for now (services/listDoubts.ts).
    const reconcileMovieGenre = async (genre: any, doubtKey: string): Promise<"doubted" | void> => {
      const vodKey    = `vod_streams_${genre.id}`;
      const seriesKey = `series_list_${genre.id}`;

      const page1Res    = await provider.getMovies({ category: genre.id, page: 1 });
      const portalTotal = Number(page1Res?.js?.total_items ?? 0);
      const page1Items: any[] = page1Res?.js?.data || [];
      if (portalTotal === 0 || page1Items.length === 0) return;

      const existingMovies  = await xtreamCache.get<any[]>(vodKey)    || [];
      const existingSeries  = isNativeSeries ? [] : (await xtreamCache.get<any[]>(seriesKey) || []);
      const localTotal      = existingMovies.length + existingSeries.length;
      const diff            = portalTotal - localTotal;

      if (diff === 0) {
        logger.info(`[Catchup] ${vodKey}: in sync (total=${portalTotal}), skipping`);
        return;
      }

      const existingMovieIds  = new Set(existingMovies.map((m: any) => String(m.stream_id)));
      const existingSeriesIds = new Set(existingSeries.map((s: any) => String(s.series_id)));

      if (diff > 0) {
        // ── Incremental add: scan from front, stop once balance reaches diff ────
        // "balance" = items added so far - items confirmed deleted so far
        // This handles mixed cases: e.g. portal removed 8 and added 13 (net +5).
        logger.info(`[Catchup] ${vodKey}: net +${diff} — incremental scan (local=${localTotal}, portal=${portalTotal})`);

        const toAddMovies: any[]  = [];
        const toAddSeries: any[]  = [];
        const seenPortalIds       = new Set<string>();
        let read = 0; // entries read: fewer than the portal counts is a scan that broke off
        let balance = 0;
        let done    = false;

        for (let page = 1; !done; page++) {
          const items: any[] = page === 1 ? page1Items : ((await provider.getMovies({ category: genre.id, page }))?.js?.data || []);
          if (items.length === 0) break;

          read += items.length;
          for (const item of items) {
            const id       = String(item.id);
            const isSeries = item[seriesFlag()] == 1;
            seenPortalIds.add(`${isSeries ? "s" : "m"}:${id}`);

            const isNew = isSeries ? !existingSeriesIds.has(id) : !existingMovieIds.has(id);
            if (isNew) {
              if (isSeries) toAddSeries.push(item); else toAddMovies.push(item);
              balance++;
              if (balance >= diff) { done = true; break; }
            }
          }
        }

        // Any local items NOT seen in the pages we scanned were deleted from portal
        const missing = {
          films: [...existingMovieIds].filter(id => seenPortalIds.has(`m:${id}`) === false && balance < diff && read >= portalTotal),
          shows: [...existingSeriesIds].filter(id => seenPortalIds.has(`s:${id}`) === false && balance < diff && read >= portalTotal),
        };
        const go = await mayGo(doubtKey, missing, { films: existingMovieIds.size, shows: existingSeriesIds.size });
        const deletedMovieIds  = new Set(go.films);
        const deletedSeriesIds = new Set(go.shows);

        if (onRemoved) {
          for (const id of deletedMovieIds) await onRemoved(`movie_${id}`, genre.id);
          for (const id of deletedSeriesIds) await onRemoved(`series_${id}`, genre.id);
        }

        const keptMovies  = existingMovies.filter((m: any) => !deletedMovieIds.has(String(m.stream_id)));
        const keptSeries  = existingSeries.filter((s: any) => !deletedSeriesIds.has(String(s.series_id)));

        if (toAddMovies.length > 0 || deletedMovieIds.size > 0) {
          const all = [
            ...toAddMovies.map((m, i) => mapVodItem(m, i + 1, genre.id)),
            ...keptMovies.map((m: any, i: number) => ({ ...m, num: toAddMovies.length + i + 1 })),
          ];
          await xtreamCache.set(vodKey, all);
          logger.info(`[Catchup] ${vodKey}: +${toAddMovies.length} added, -${deletedMovieIds.size} removed (total=${all.length})`);
        }
        if (!isNativeSeries && (toAddSeries.length > 0 || deletedSeriesIds.size > 0)) {
          const all = [
            ...toAddSeries.map((s, i) => mapSeriesItem(s, i + 1, genre.id)),
            ...keptSeries.map((s: any, i: number) => ({ ...s, num: toAddSeries.length + i + 1 })),
          ];
          await xtreamCache.set(seriesKey, all);
          logger.info(`[Catchup] ${seriesKey}: +${toAddSeries.length} added, -${deletedSeriesIds.size} removed (total=${all.length})`);
        }
        if (go.films.length + go.shows.length < missing.films.length + missing.shows.length) return "doubted";

      } else {
        // ── Deletions detected: scan ALL pages to find what's gone, pick up new items too ──
        logger.info(`[Catchup] ${vodKey}: net ${diff} — scanning all pages to find deletions (local=${localTotal}, portal=${portalTotal})`);

        const portalMovieIds  = new Set<string>();
        const portalSeriesIds = new Set<string>();
        const toAddMovies: any[] = [];
        const toAddSeries: any[] = [];

        const allPortalItems = [
          ...page1Items,
          ...await fetchAllPages(async (page) => {
            const res = await provider.getMovies({ category: genre.id, page });
            return res?.js?.data || [];
          }, 2),
        ];

        if (allPortalItems.length < portalTotal) return incomplete(vodKey, allPortalItems.length, portalTotal);
        for (const item of allPortalItems) {
          const id       = String(item.id);
          const isSeries = item[seriesFlag()] == 1;
          if (isSeries) {
            portalSeriesIds.add(id);
            if (!existingSeriesIds.has(id)) toAddSeries.push(item);
          } else {
            portalMovieIds.add(id);
            if (!existingMovieIds.has(id)) toAddMovies.push(item);
          }
        }

        const missing = {
          films: [...existingMovieIds].filter((id) => !portalMovieIds.has(id)),
          shows: [...existingSeriesIds].filter((id) => !portalSeriesIds.has(id)),
        };
        const go = await mayGo(doubtKey, missing, { films: existingMovieIds.size, shows: existingSeriesIds.size });
        const [goneMovies, goneSeries] = [new Set(go.films), new Set(go.shows)];
        const isDoubted = goneMovies.size + goneSeries.size < missing.films.length + missing.shows.length;
        // Nothing leaves: only what is new is written.
        const isWhole = !isDoubted || goneMovies.size + goneSeries.size > 0;
        const keptMovies  = existingMovies.filter((m: any) => !goneMovies.has(String(m.stream_id)));
        const removedMovieIds = go.films;
        if (onRemoved) for (const id of removedMovieIds) await onRemoved(`movie_${id}`, genre.id);
        const allMovies = [
          ...toAddMovies.map((m, i) => mapVodItem(m, i + 1, genre.id)),
          ...keptMovies.map((m: any, i: number) => ({ ...m, num: toAddMovies.length + i + 1 })),
        ];
        if (isWhole || toAddMovies.length > 0) await xtreamCache.set(vodKey, allMovies);
        logger.info(`[Catchup] ${vodKey}: -${removedMovieIds.length} removed, +${toAddMovies.length} added (total=${allMovies.length})`);

        if (!isNativeSeries) {
          const keptSeries  = existingSeries.filter((s: any) => !goneSeries.has(String(s.series_id)));
          const removedSeriesIds = go.shows;
          if (onRemoved) for (const id of removedSeriesIds) await onRemoved(`series_${id}`, genre.id);
          const allSeries = [
            ...toAddSeries.map((s, i) => mapSeriesItem(s, i + 1, genre.id)),
            ...keptSeries.map((s: any, i: number) => ({ ...s, num: toAddSeries.length + i + 1 })),
          ];
          if (isWhole || toAddSeries.length > 0) await xtreamCache.set(seriesKey, allSeries);
          logger.info(`[Catchup] ${seriesKey}: -${removedSeriesIds.length} removed, +${toAddSeries.length} added (total=${allSeries.length})`);
        }
        if (isDoubted) return "doubted";
      }
    };

    // ── Helper: reconcile a native series category from getSeries() ─────────────
    const reconcileSeriesGenre = async (genre: any, seriesKey: string): Promise<"doubted" | void> => {

      const page1Res    = await provider.getSeries({ category: genre.id, page: 1 });
      const portalTotal = Number(page1Res?.js?.total_items ?? 0);
      const page1Items: any[] = page1Res?.js?.data || [];
      if (portalTotal === 0 || page1Items.length === 0) return;

      const existing   = await xtreamCache.get<any[]>(seriesKey) || [];
      const localTotal = existing.length;
      const diff       = portalTotal - localTotal;

      if (diff === 0) {
        logger.info(`[Catchup] ${seriesKey}: in sync (total=${portalTotal}), skipping`);
        return;
      }

      const existingIds = new Set(existing.map((s: any) => String(s.series_id)));

      if (diff > 0) {
        logger.info(`[Catchup] ${seriesKey}: net +${diff} — incremental scan (local=${localTotal}, portal=${portalTotal})`);

        const toAdd: any[]  = [];
        const seenIds       = new Set<string>();
        let read = 0;
        let balance = 0;
        let done    = false;

        for (let page = 1; !done; page++) {
          const items: any[] = page === 1 ? page1Items : ((await provider.getSeries({ category: genre.id, page }))?.js?.data || []);
          if (items.length === 0) break;
          read += items.length;
          for (const item of items) {
            const id = String(item.id);
            seenIds.add(id);
            if (!existingIds.has(id)) {
              toAdd.push(item);
              balance++;
              if (balance >= diff) { done = true; break; }
            }
          }
        }

        const missing = [...existingIds].filter(id => !seenIds.has(id) && balance < diff && read >= portalTotal);
        const deletedIds = new Set((await mayGo(seriesKey, { films: [], shows: missing }, { films: 0, shows: existingIds.size })).shows);
        if (onRemoved) for (const id of deletedIds) await onRemoved(`series_${id}`, genre.id);
        const kept       = existing.filter((s: any) => !deletedIds.has(String(s.series_id)));
        const all        = [
          ...toAdd.map((s, i) => mapSeriesItem(s, i + 1, genre.id)),
          ...kept.map((s: any, i: number) => ({ ...s, num: toAdd.length + i + 1 })),
        ];
        await xtreamCache.set(seriesKey, all);
        logger.info(`[Catchup] ${seriesKey}: +${toAdd.length} added, -${deletedIds.size} removed (total=${all.length})`);
        if (deletedIds.size < missing.length) return "doubted";

      } else {
        logger.info(`[Catchup] ${seriesKey}: net ${diff} — scanning all pages to find deletions (local=${localTotal}, portal=${portalTotal})`);

        const allPortalItems = [
          ...page1Items,
          ...await fetchAllPages(async (page) => {
            const res = await provider.getSeries({ category: genre.id, page });
            return res?.js?.data || [];
          }, 2),
        ];

        if (allPortalItems.length < portalTotal) return incomplete(seriesKey, allPortalItems.length, portalTotal);
        const portalIds = new Set(allPortalItems.map((s: any) => String(s.id)));
        const toAdd     = allPortalItems.filter((s: any) => !existingIds.has(String(s.id)));
        const missing   = [...existingIds].filter((id) => !portalIds.has(id));
        const removedIds = (await mayGo(seriesKey, { films: [], shows: missing }, { films: 0, shows: existingIds.size })).shows;
        const gone      = new Set(removedIds);
        const kept      = existing.filter((s: any) => !gone.has(String(s.series_id)));
        if (onRemoved) for (const id of removedIds) await onRemoved(`series_${id}`, genre.id);
        const all       = [
          ...toAdd.map((s, i) => mapSeriesItem(s, i + 1, genre.id)),
          ...kept.map((s: any, i: number) => ({ ...s, num: toAdd.length + i + 1 })),
        ];
        await xtreamCache.set(seriesKey, all);
        logger.info(`[Catchup] ${seriesKey}: -${removedIds.length} removed, +${toAdd.length} added (total=${all.length})`);
        if (removedIds.length < missing.length) return "doubted";
      }
    };

    // Any end but a doubt ends the doubt there was; so does a scan that broke off.
    const compare = async (genre: any, key: string, reconcile: typeof reconcileMovieGenre) => {
      let end: "doubted" | void = undefined;
      try { end = await reconcile(genre, key); } finally { if (end !== "doubted") await forgetDoubt(key); }
    };

    // Another profile's categories are not this portal's to compare.
    const matchesFilter = (id: string) => !ofOtherProfile(id, activeSlot()) && (!genreFilter || genreFilter.has(id));
    const pace = async () => { if (throttleMs > 0) await new Promise((r) => setTimeout(r, throttleMs)); };

    const movieGenres = await readGenres("movie");
    const pass = patience();
    for (const genre of movieGenres) {
      if (!genre.id || genre.id === "*" || !matchesFilter(String(genre.id))) continue;
      try { await inHeavyTurn(`comparing category ${genre.id}`, () => compare(genre, `vod_streams_${genre.id}`, reconcileMovieGenre), { pass }); } catch (e: any) { logger.error(`[Catchup] Failed ${genre.id}: ${e.message}`); }
      await pace();
    }

    // Portal A: series-only genres not covered by movie genres loop
    if (!isNativeSeries) {
      const processedIds = new Set(movieGenres.map((g: any) => String(g.id)));
      const seriesGenres = await readGenres("series");
      for (const genre of seriesGenres) {
        if (!genre.id || genre.id === "*" || processedIds.has(String(genre.id)) || !matchesFilter(String(genre.id))) continue;
        try { await inHeavyTurn(`comparing category ${genre.id}`, () => compare(genre, `series_list_${genre.id}`, reconcileMovieGenre), { pass }); } catch (e: any) { logger.error(`[Catchup] Failed series-only genre ${genre.id}: ${e.message}`); }
        await pace();
      }
    }

    // Portal B: native series categories via getSeries()
    if (isNativeSeries) {
      const seriesGenres = await readGenres("series");
      for (const genre of seriesGenres) {
        if (!genre.id || genre.id === "*" || !matchesFilter(String(genre.id))) continue;
        try { await inHeavyTurn(`comparing category ${genre.id}`, () => compare(genre, `series_list_${genre.id}`, reconcileSeriesGenre), { pass }); } catch (e: any) { logger.error(`[Catchup] Failed series ${genre.id}: ${e.message}`); }
        await pace();
      }
    }

    logger.info("[Catchup] Scan complete");
    return true;
  } finally {
    catchupRunning = false;
  }
}

export async function cleanupGenres(): Promise<void> {
  if (listsByRust()) {
    await askLists("run", { task: "clean" });
    forgetGenres();
    return;
  }
  const movieGenres = await readGenres("movie");
  const seriesGenres = await readGenres("series");
  // Then one kind's list says nothing of the other's category with the same number.
  const isNativeSeries = await isNativeSeriesSource();

  for (const genre of movieGenres) {
    if (!genre.id || genre.id === "*") continue;
    const vodCached = await xtreamCache.get<any[]>(`vod_streams_${genre.id}`);
    const seriesCached = await xtreamCache.get<any[]>(`series_list_${genre.id}`);
    // Delete if vod cache is explicitly empty, or if vod is missing but series has data (confirmed series-only)
    const shouldDelete = (vodCached !== undefined && vodCached.length === 0) ||
                         (!isNativeSeries && vodCached === undefined && seriesCached !== undefined && seriesCached.length > 0);
    if (shouldDelete) {
      await deleteGenre(genre, "movie");
      logger.info(`[Cleanup] Removed movie genre ${genre.id} (${genre.title}) from movie genres`);
    }
  }

  for (const genre of seriesGenres) {
    if (!genre.id || genre.id === "*") continue;
    const seriesCached = await xtreamCache.get<any[]>(`series_list_${genre.id}`);
    const vodCached = await xtreamCache.get<any[]>(`vod_streams_${genre.id}`);
    // Delete if series cache is explicitly empty, or if series is missing but vod has data (confirmed movies-only)
    const noSeriesData = (seriesCached !== undefined && seriesCached.length === 0) ||
                         (!isNativeSeries && seriesCached === undefined && vodCached !== undefined && vodCached.length > 0);
    if (noSeriesData) {
      await deleteGenre(genre, "series");
      logger.info(`[Cleanup] Removed series genre ${genre.id} (${genre.title}) from series genres — no series data`);
      continue;
    }
    // If series exist, check if any have episodes — skip if series_info not yet populated
    if (seriesCached && seriesCached.length > 0) {
      let hasAnyEpisodes = false;
      let allInfoAvailable = true;
      for (const series of seriesCached) {
        const info = await xtreamCache.get<any>(`series_info_${series.series_id}`);
        if (info === undefined) { allInfoAvailable = false; break; }
        const totalEps = Object.values(info.episodes || {}).reduce((sum: number, eps: any) => sum + (Array.isArray(eps) ? eps.length : 0), 0);
        if (totalEps > 0) { hasAnyEpisodes = true; break; }
      }
      if (allInfoAvailable && !hasAnyEpisodes) {
        await deleteGenre(genre, "series");
        logger.info(`[Cleanup] Removed series genre ${genre.id} (${genre.title}) from series genres — all series have 0 episodes`);
      }
    }
  }
}

// Portal requests go through the background queue (services/portalPace.ts).
export function warmVodCache(): Promise<boolean> {
  if (listsByRust()) return startInRust("films");
  return inBackground(() => warmVodCacheNow());
}

async function warmVodCacheNow(): Promise<boolean> {
  if (vodWarmRunning) { logger.info("[XtreamVod] Warm already running, skipping"); return false; }
  vodWarmRunning = true;
  let newContentFound = false;
  try {
    const isNativeSeries = await isNativeSeriesSource();
    const genres = await readGenres("movie");
    const provider = serverManager.getProvider();

    const pass = patience();
    for (const genre of genres) {
      if (!genre.id || genre.id === "*") continue;
      await inHeavyTurn(`the films of category ${genre.id}`, async () => {
        const cacheKey = `vod_streams_${genre.id}`;
        try {
          const existing = await xtreamCache.get<any[]>(cacheKey) || [];
          const existingSeries = isNativeSeries ? [] : await xtreamCache.get<any[]>(`series_list_${genre.id}`);
          const existingMovieIds  = new Set(existing.map((m: any) => String(m.stream_id)));
          const existingSeriesIds = new Set((existingSeries || []).map((s: any) => String(s.series_id)));
          const isKnown = (item: any) =>
            existingMovieIds.has(String(item.id)) || existingSeriesIds.has(String(item.id));

          const newRaw = await fetchUntilKnown(
            async (page) => {
              const res = await provider.getMovies({ category: genre.id, page });
              return filmsOnly(res?.js?.data || [], isNativeSeries);
            },
            isKnown,
          );
          const newMovies = newRaw.filter((i: any) => i[seriesFlag()] != 1);
          const newSeries = newRaw.filter((i: any) => i[seriesFlag()] == 1);

          if (newMovies.length === 0 && newSeries.length === 0) {
            // vod_streams up to date — but check if series were ever discovered for this category
            if (existingSeries === undefined) {
              // First time: full scan to find any series buried in the category
              const seriesKey = `series_list_${genre.id}`;
              const allItems = await fetchAllPages(async (page) => {
                const res = await provider.getMovies({ category: genre.id, page });
                return res?.js?.data || [];
              });
              const seriesItems = allItems.filter((i: any) => i[seriesFlag()] == 1);
              if (seriesItems.length > 0) {
                await xtreamCache.set(seriesKey, seriesItems.map((s: any, idx: number) => mapSeriesItem(s, idx + 1, genre.id)));
                await upsertGenre(genre, "series");
                logger.info(`[XtreamVOD] ${seriesKey}: discovered ${seriesItems.length} series (first scan)`);
              } else {
                await xtreamCache.set(seriesKey, []); // mark as scanned so we don't re-scan next time
              }
            } else if (existingSeries.length > 0) {
              await upsertGenre(genre, "series"); // keep genre registered
            }
            if (existing.length > 0) await xtreamCache.set(cacheKey, existing);
            logger.info(`[XtreamVOD] ${cacheKey}: up to date, skipping`);
            return;
          }

          if (newMovies.length > 0) {
            newContentFound = true;
            const result = [
              ...newMovies.map((m, idx) => mapVodItem(m, idx + 1, genre.id)),
              ...existing.map((m: any, idx: number) => ({ ...m, num: newMovies.length + idx + 1 })),
            ];
            await xtreamCache.set(cacheKey, result);
            logger.info(`[XtreamVOD] ${cacheKey}: ${existing.length === 0 ? "warmed" : "added"} ${newMovies.length} movies (total=${result.length})`);
          }

          if (newSeries.length > 0) {
            newContentFound = true;
            const seriesKey = `series_list_${genre.id}`;
            const result = [
              ...newSeries.map((s, idx) => mapSeriesItem(s, idx + 1, genre.id)),
              ...(existingSeries || []).map((s: any, idx: number) => ({ ...s, num: newSeries.length + idx + 1 })),
            ];
            await xtreamCache.set(seriesKey, result);
            logger.info(`[XtreamVOD] ${seriesKey}: ${(existingSeries || []).length === 0 ? "warmed" : "added"} ${newSeries.length} series (total=${result.length})`);
            // Category has series — register it in series genres so it's visible in the series section
            await upsertGenre(genre, "series");

          }

        } catch (e: any) {
          logger.error(`[XtreamVOD] Failed to warm ${cacheKey}: ${e.message}`);
        }
      }, { pass });
    }

  } finally {
    vodWarmRunning = false;
  }
  return newContentFound;
}
