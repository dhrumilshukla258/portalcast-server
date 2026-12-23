// The viewer store (plan, Phase 2): every viewer's watch progress in memory, so Continue
// Watching, "already watched" checks and Home rows never query user_progress. A viewer is a
// user on an IPTV profile (userId + profileId), the key progress has always used.
//
// This module is the only writer of user_progress (test/ownership.test.ts). Writes go to
// SQLite first; the row is then read back and put in memory, so memory holds exactly what the
// table holds, timestamps included. Writes to one row run one after another. Bulk changes
// (a pruned title, merged duplicates, sealing old stream links) reload the store: the table is
// small (78 rows for 5 viewers on the live data, ~37 KB).
//
// Behind the Rust front door Rust writes most rows itself (rust/crates/accounts/src/viewer_writes.rs), so memory
// would go stale: the table is read whenever someone asks, and nothing is trusted from before. The
// counters below are then two halves: what this server changed and what the front door reported
// (addFrontCounts, infra/viewerSync.ts). Each half only grows and the versions use the sum, so
// neither half can undo or miss the other's change, whatever order they are told in.
//
// Rows are kept as Sequelize gives them (toJSON(): completed a boolean, dates as Date, meta as
// the column returns it), so the routes answer exactly as before.

import { Transaction } from "sequelize";
import { UserProgress } from "@/models/UserProgress";
import { logger } from "@/infra/logger";
import { sealCmd, isUpstreamLink } from "@/infra/sealedCmd";
import { behindFrontDoor } from "@/infra/frontDoor";

export interface ProgressRow {
  userId: number;
  profileId: number;
  mediaId: string;
  progress: number;
  completed: boolean;
  meta: any;
  createdAt: Date;
  updatedAt: Date;
}

type Viewer = Map<string, ProgressRow>;
let viewers = new Map<string, Viewer>();
let loaded: Promise<void> | null = null;
/** Bumped on every change: Home rows and other derived data compare it (Phase 2 nearline). */
let generation = 0;
/**
 * Finer than [generation], for Home (content/home.ts, infra/answerVersion.ts): one viewer's own
 * changes, and changes to what anyone has watched (the "Popular on this server" row). A
 * position saved every 30 s while someone watches moves only that viewer's (owner, 2026-10-23:
 * one viewer's playback emptied every viewer's cached Home).
 */
let loadGeneration = 0;
const ownGeneration = new Map<string, number>();
let watchedGeneration = 0;
const MONTH_MS = 30 * 86_400_000; // the window "Popular on this server" counts
/** What the front door counted for its own writes, on top of the counters above. */
const front = { generation: 0, watched: 0, own: new Map<string, number>() };
const listeners: ((userId: number, profileId: number) => void)[] = [];

/** No active IPTV profile: as before (a query on profileId undefined failed), an error. */
const viewerKey = (userId: number | undefined, profileId: number | undefined) => {
  if (userId === undefined || profileId === undefined) throw new Error(userId === undefined ? "no user" : "no active profile");
  return `${userId}:${profileId}`;
};

/** Byte order (SQLite's BINARY collation): the order the primary key index returns mediaIds. */
const binaryCmp = (a: string, b: string) => Buffer.compare(Buffer.from(a, "utf8"), Buffer.from(b, "utf8"));

const clone = (r: ProgressRow): ProgressRow => ({
  ...r,
  meta: r.meta && typeof r.meta === "object" ? structuredClone(r.meta) : r.meta,
  createdAt: new Date(r.createdAt),
  updatedAt: new Date(r.updatedAt),
});

/** Table rows as the store holds them. */
const stored = async (where?: Record<string, unknown>, transaction?: Transaction): Promise<ProgressRow[]> =>
  (await UserProgress.findAll({ ...(where ? { where } : {}), transaction })).map((r) => r.toJSON() as ProgressRow);

let loadsStarted = 0;
let loadShown = 0;
async function readTable(): Promise<void> {
  const mine = ++loadsStarted;
  const rows = await stored();
  // A load that began later has already finished: its rows are newer.
  if (mine < loadShown) return;
  loadShown = mine;
  const next = new Map<string, Viewer>();
  for (const plain of rows) {
    const key = viewerKey(plain.userId, plain.profileId);
    let v = next.get(key);
    if (!v) next.set(key, (v = new Map()));
    v.set(String(plain.mediaId), plain);
  }
  viewers = next;
}

async function loadAll(): Promise<void> {
  await readTable();
  generation++;
  loadGeneration++;
}

/** Loads the store once (later calls wait for the same load). Behind the front door: reads the
 *  table again, so what allViewerRows gives next is current. */
export function viewersReady(): Promise<void> {
  if (behindFrontDoor) return readTable();
  if (!loaded) loaded = loadAll().catch((e) => { loaded = null; throw e; });
  return loaded;
}

/** The front door changed rows (it ended what a hidden title had, or sealed links). */
export const reloadViewers = (): Promise<void> => reload();

/** Reloads everything from the table (after a bulk change). */
async function reload(changedViewers?: { userId: number; profileId: number }[]): Promise<void> {
  if (!behindFrontDoor) await viewersReady();
  await loadAll();
  for (const v of changedViewers ?? []) for (const fn of listeners) fn(v.userId, v.profileId);
}

export function viewerGeneration(): number {
  return generation + front.generation;
}

/** Changes when this viewer's history changes, or when what anyone has watched changes. */
export function viewerGenerationOf(userId: number, profileId: number): string {
  const key = `${userId}:${profileId}`;
  return `${loadGeneration}.${(ownGeneration.get(key) ?? 0) + (front.own.get(key) ?? 0)}.${watchedGeneration + front.watched}`;
}

/** viewerGenerationOf in parts, for every viewer of one profile at once (the Rust front
 *  door's answer stamp): `${load}.${own[userId] ?? 0}.${watched}`. */
export function viewerGenerationParts(profileId: number): { load: number; own: Record<string, number>; watched: number } {
  const own = ownOf(ownGeneration, profileId);
  for (const [user, gen] of Object.entries(ownOf(front.own, profileId))) own[user] = (own[user] ?? 0) + gen;
  return { load: loadGeneration, own, watched: watchedGeneration + front.watched };
}

function ownOf(counts: Map<string, number>, profileId: number): Record<string, number> {
  const own: Record<string, number> = {};
  const suffix = `:${profileId}`;
  for (const [key, gen] of counts) if (key.endsWith(suffix)) own[key.slice(0, -suffix.length)] = gen;
  return own;
}

/** This server's half of the counters alone, for the front door, which adds its own. */
export function nodeViewerCounts(profileId: number | undefined): { generation: number; load: number; own: Record<string, number>; watched: number } {
  return { generation, load: loadGeneration, own: profileId === undefined ? {} : ownOf(ownGeneration, profileId), watched: watchedGeneration };
}

/** The front door's half, as it reports it after its writes: totals since it started, so a
 *  report that comes twice or late changes nothing. `own` holds the viewers ("user:profile")
 *  whose rows changed; their listeners are called. */
export function addFrontCounts(counts: { generation: number; watched: number; own: Record<string, number> }): void {
  front.generation = Math.max(front.generation, counts.generation);
  front.watched = Math.max(front.watched, counts.watched);
  for (const [key, gen] of Object.entries(counts.own)) {
    front.own.set(key, Math.max(front.own.get(key) ?? 0, gen));
    const [userId, profileId] = key.split(":").map(Number);
    for (const fn of listeners) fn(userId, profileId);
  }
}

/** A save changed what this row counts for in others' Home: watched or not, or a watched title
 *  coming back into the last 30 days. */
function watchedChanged(before: ProgressRow | undefined, after: ProgressRow | undefined): boolean {
  const was = !!before && isWatched(before), is = !!after && isWatched(after);
  if (was !== is) return true;
  return is && !!before && new Date(before.updatedAt).getTime() < Date.now() - MONTH_MS;
}

/** Called after a viewer's progress changed (Phase 2: their Home rows are rebuilt). */
export function onViewerChange(fn: (userId: number, profileId: number) => void): void {
  listeners.push(fn);
}

/** A viewer's rows in primary key order (as findAll({ where: { userId, profileId } }) returned
 *  them), as copies the caller may change. */
export async function progressRows(userId: number | undefined, profileId: number | undefined): Promise<ProgressRow[]> {
  const key = viewerKey(userId, profileId);
  const rows = behindFrontDoor ? await stored({ userId, profileId }) : await viewersReady().then(() => [...(viewers.get(key)?.values() ?? [])]);
  return rows.sort((a, b) => binaryCmp(a.mediaId, b.mediaId)).map(clone);
}

/** Every viewer's rows (copies), for server-wide figures such as what is popular here. Call
 *  after viewersReady(). */
export function allViewerRows(): { userId: number; profileId: number; rows: ProgressRow[] }[] {
  const out: { userId: number; profileId: number; rows: ProgressRow[] }[] = [];
  for (const v of viewers.values()) {
    const rows = [...v.values()].map(clone);
    if (rows.length) out.push({ userId: rows[0].userId, profileId: rows[0].profileId, rows });
  }
  return out;
}

/** A viewer's rows, most recently updated first (copies). */
export async function recentProgress(userId: number | undefined, profileId: number | undefined, limit: number): Promise<ProgressRow[]> {
  // Home (content/home.ts) reads its viewer here, then everyone's rows from allViewerRows.
  if (behindFrontDoor) await viewersReady();
  const rows = await progressRows(userId, profileId);
  return rows.sort((a, b) => b.updatedAt.getTime() - a.updatedAt.getTime()).slice(0, limit);
}

// ── writes ─────────────────────────────────────────────────────────────────────

const rowQueue = new Map<string, Promise<unknown>>();
/** Runs `fn` after any earlier write to the same row. */
function serial<T>(key: string, fn: () => Promise<T>): Promise<T> {
  const prev = rowQueue.get(key) ?? Promise.resolve();
  const next = prev.catch(() => undefined).then(fn);
  rowQueue.set(key, next);
  // Whoever called hears of a failure. This promise is another one: an error nobody takes ends the process.
  const done = () => { if (rowQueue.get(key) === next) rowQueue.delete(key); };
  next.then(done, done);
  return next;
}

const MAX_ALSO_WATCHED = 2000;
const texts = (list: unknown): string[] => (Array.isArray(list) ? list.filter((x): x is string => typeof x === "string") : []);

const isSeriesMeta = (meta: any): boolean => meta?.type === "series" || meta?.is_series === 1;
/** An id in a meta is text or a whole number. */
const idText = (id: unknown): string | null => ((typeof id === "string" && id !== "") || Number.isSafeInteger(id) ? String(id) : null);

/** How older web apps finished an episode: its own row (`itemId`) says "play the next one"
 *  (`playbackFileId`), not started. */
function isHandOver(row: ProgressRow, meta: any): boolean {
  const next = idText(meta?.playbackFileId);
  return isSeriesMeta(meta) && (Number(row.progress) || 0) <= 2 && idText(meta.itemId) === row.mediaId && next !== null && next !== row.mediaId;
}

/** The file a row is about (a hand-over row: the finished one). */
const fileOf = (meta: any): string | null => idText(meta?.itemId) ?? idText(meta?.playbackFileId) ?? idText(meta?.id);

/** A row of one of the show's episodes, from an app that did not store `catalogId`. Never by
 *  title: two shows can have the same one. */
export function isOfShow(row: ProgressRow, contentId: string): boolean {
  const meta = metaOf(row);
  return contentId.startsWith("series_") && isSeriesMeta(meta) && idText(meta.mediaId) === contentId.slice("series_".length);
}

/**
 * A "watched" mark outlives a save from an app that does not know of it: a row that was completed,
 * (also the older web apps' way) or said `watched`, says so while it is in progress again, and the episodes a show's row names in
 * `alsoWatched` stay. So does `episodeCardId`, which ties the mark to its episode, when the save is
 * about the same file and does not name one. Only removing the row takes them away. (Rust: viewer_writes.rs keep_marks.)
 */
function keepMarks(before: ProgressRow | undefined, completed: boolean, meta: any): any {
  if (!before || !meta || typeof meta !== "object" || Array.isArray(meta)) return meta;
  const had = metaOf(before);
  const kept = { ...meta };
  const mark = before.completed || had?.watched === true || isHandOver(before, had);
  if (mark && !completed) kept.watched = true;
  const card = idText(had?.episodeCardId), file = fileOf(had);
  if (mark && card && file && !idText(meta.episodeCardId) && fileOf(meta) === file) kept.episodeCardId = card;
  const also = texts(had?.alsoWatched);
  if (also.length) kept.alsoWatched = [...new Set([...also, ...texts(meta.alsoWatched)])].slice(0, MAX_ALSO_WATCHED);
  return kept;
}

/** Saves a position (the PUT /api/user/progress write), then puts the stored row in memory. */
export async function saveProgress(userId: number | undefined, profileId: number | undefined, mediaId: string, progress: number, completed: boolean, meta: any): Promise<void> {
  if (!behindFrontDoor) await viewersReady();
  const key = viewerKey(userId, profileId);
  const where = { userId: userId!, profileId: profileId!, mediaId };
  await serial(`${key}|${mediaId}`, async () => {
    // One transaction, begun as a writer: Rust may write the same row between the read and the write.
    const [before, after] = await UserProgress.sequelize!.transaction({ type: Transaction.TYPES.IMMEDIATE }, async (transaction) => {
      const [was] = await stored(where, transaction);
      await UserProgress.upsert({ ...where, progress, completed, meta: keepMarks(was, completed, meta) }, { transaction });
      return [was, (await stored(where, transaction))[0]];
    });
    if (!behindFrontDoor) {
      let v = viewers.get(key);
      if (!v) viewers.set(key, (v = new Map()));
      if (after) v.set(mediaId, after); else v.delete(mediaId);
    }
    generation++;
    ownGeneration.set(key, (ownGeneration.get(key) ?? 0) + 1);
    if (watchedChanged(before, after)) watchedGeneration++;
  });
  for (const fn of listeners) fn(userId!, profileId!);
}

/** Removes one title from a viewer's history, or all of it when `mediaId` is omitted. */
export async function deleteProgress(userId: number | undefined, profileId: number | undefined, mediaId?: string): Promise<void> {
  if (!behindFrontDoor) await viewersReady();
  const key = viewerKey(userId, profileId);
  const where = { userId: userId!, profileId: profileId!, ...(mediaId !== undefined ? { mediaId } : {}) };
  let removed: (ProgressRow | undefined)[];
  if (behindFrontDoor) {
    removed = await stored(where);
    await UserProgress.destroy({ where });
  } else {
    await UserProgress.destroy({ where });
    const v = viewers.get(key);
    removed = !v ? [] : mediaId !== undefined ? [v.get(mediaId)] : [...v.values()];
    if (v) { if (mediaId !== undefined) v.delete(mediaId); else v.clear(); }
  }
  generation++;
  ownGeneration.set(key, (ownGeneration.get(key) ?? 0) + 1);
  if (removed.some((r) => r && isWatched(r))) watchedGeneration++;
  for (const fn of listeners) fn(userId!, profileId!);
}

/** An account that goes: its rows on every profile, in the caller's transaction. What this returns is called
 *  once that is committed: only then does the store forget them. */
export async function deleteAllProgressOf(userId: number, transaction: Transaction): Promise<() => void> {
  const removed = await stored({ userId }, transaction);
  await UserProgress.destroy({ where: { userId }, transaction });
  return () => {
    for (const profileId of new Set(removed.map((r) => r.profileId))) {
      const key = viewerKey(userId, profileId);
      viewers.delete(key);
      ownGeneration.set(key, (ownGeneration.get(key) ?? 0) + 1);
      for (const fn of listeners) fn(userId, profileId);
    }
    if (removed.length) generation++;
    if (removed.some(isWatched)) watchedGeneration++;
  };
}

/** A title removed from the catalog: its rows go for every viewer. Returns how many. */
export async function deleteProgressForMedia(mediaId: string): Promise<number> {
  const affected = await viewersWith(mediaId);
  const n = await UserProgress.destroy({ where: { mediaId } });
  if (n) await reload(affected);
  return n;
}

/** Duplicate titles merged: rows on the removed id move to the kept one. Returns how many. */
export async function repointProgress(fromMediaId: string, toMediaId: string): Promise<number> {
  const affected = await viewersWith(fromMediaId);
  const [n] = await UserProgress.update({ mediaId: toMediaId }, { where: { mediaId: fromMediaId } });
  if (n) await reload(affected);
  return n || 0;
}

async function viewersWith(mediaId: string): Promise<{ userId: number; profileId: number }[]> {
  if (behindFrontDoor) return (await stored({ mediaId })).map(({ userId, profileId }) => ({ userId, profileId }));
  await viewersReady();
  const out: { userId: number; profileId: number }[] = [];
  for (const v of viewers.values()) { const r = v.get(mediaId); if (r) out.push({ userId: r.userId, profileId: r.profileId }); }
  return out;
}

/**
 * Watch-progress records that stored a raw upstream stream link (23 on the live server,
 * 2026-10-20: CDN links a browser had received for an episode): sealed in place, so
 * resuming still works and nothing readable is left (infra/sealedCmd.ts).
 */
export async function sealProgressLinks(): Promise<void> {
  const rows = await UserProgress.findAll();
  let sealed = 0;
  for (const row of rows) {
    // Comes back as JSON text on this table; parsed here, written back as an object (the
    // column stringifies it once: writing the text back would encode it twice).
    const stored: any = row.meta;
    let meta: any = stored;
    if (typeof stored === "string") {
      try { meta = JSON.parse(stored); } catch { continue; }
    }
    if (!meta || typeof meta !== "object" || !isUpstreamLink(meta.cmd)) continue;
    row.meta = { ...meta, cmd: sealCmd(meta.cmd) };
    row.changed("meta", true);
    await row.save({ silent: true }); // watched when it was: its place in Continue Watching stays
    sealed++;
  }
  logger.info(`[MetaEnrich] progress records: sealed the stream link in ${sealed} of ${rows.length}`);
  if (sealed) await reload();
}

// ── what a progress row says (shared by recommendations and Home rows) ────────

/** A row counts as watching (a taste signal) once this much of it was played, or it is done. */
export const MIN_WATCH_PERCENT = 20;

/** The row's meta as an object (it can come back as JSON text from this table). */
function metaOf(p: any): any {
  let meta = p.meta;
  if (typeof meta === "string") {
    try { meta = JSON.parse(meta); } catch { meta = null; }
  }
  return meta;
}

/**
 * How much of it was watched, in percent: `meta.progressPercent` (computed by the client at
 * save time), else progress / meta.duration for older rows; null when unknown.
 */
export function watchPercent(p: any): number | null {
  const meta = metaOf(p);
  if (meta && typeof meta.progressPercent === "number") return meta.progressPercent;
  if (meta && typeof meta.duration === "number" && meta.duration > 0 && typeof p.progress === "number") {
    return (p.progress / meta.duration) * 100;
  }
  return null;
}

/** Completed, or watched at least MIN_WATCH_PERCENT: a genuine signal, not an open-and-close. */
export function isWatched(p: any): boolean {
  return !!p.completed || (watchPercent(p) ?? 0) >= MIN_WATCH_PERCENT;
}

/**
 * The catalog id (content_meta id) the client stored in meta.catalogId. mediaId is the
 * portal's playback-file id, which for titles opened from Discover differs from it.
 */
export function catalogIdOf(p: any): string | null {
  const meta = metaOf(p);
  return (meta && typeof meta === "object" && meta.catalogId) || null;
}

/** movie / series: meta.type, else the catalogId prefix; null when unknown. */
export function progressType(p: any): "movie" | "series" | null {
  const meta = metaOf(p);
  if (meta && typeof meta === "object" && (meta.type === "movie" || meta.type === "series")) return meta.type;
  const catalogId = catalogIdOf(p);
  if (catalogId?.startsWith("movie_")) return "movie";
  if (catalogId?.startsWith("series_")) return "series";
  return null;
}

/** Content ids a row may be: its catalogId, else both movie_/series_ guesses. */
export function contentIdsOf(p: any): string[] {
  const catalogId = catalogIdOf(p);
  return catalogId ? [catalogId] : [`movie_${p.mediaId}`, `series_${p.mediaId}`];
}
