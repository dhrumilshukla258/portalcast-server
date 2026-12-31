// Catalog snapshot lifecycle (plan, Phase 1): load or build, watch the change log, rebuild,
// swap, save. Behind the `catalogSnapshot` setting (off by default) until Phase 1b moves the
// routes onto it: running beside today's in-memory views would cost ~160 MB more on a 1 GB
// container, so it goes live together with the readers that let those views be retired.
//
// Two ways to hold it (setting `catalogHold`): "always" keeps the loaded snapshot (`current`) for
// good; "onDemand" (behind the Rust front door only) keeps just the version and header of the
// finished file (`kept`) and loads the snapshot when a reader asks (loadCatalog), dropping it after
// 5 idle minutes. Everything that depends on "a usable file exists" (the answer version, the poll,
// rebuildCatalogSoon) reads `kept`, not `current`. One lock (withHeavyLock) keeps a build, a load and
// an index build from running together.
//
// Rebuilds on change (merged: 60 s after the first change, at most every 10 min, and only when the
// changes are worth a new file or the file is 12 hours old: changes.ts isWorthAFile). Between
// rebuilds, readers check each category list against the cache version the snapshot matches
// (listMatchesSnapshot) and read a changed list from the cache instead (catalog/views.ts).

import { noteVersion, versionByRust } from "@/content/titlesFromRust";
import path from "path";
import { sequelize } from "@/db";
import { dataDir, databasePath } from "@/infra/paths";
import { logger } from "@/infra/logger";
import { setting, settingSource, onSettingChange } from "@/config/settings";
import { behindFrontDoor, frontDoorCall, frontDoorTls } from "@/infra/frontDoor";
import { readGenres } from "@/infra/storage";
import { buildSnapshot, type BuildInput, type ColumnSpec } from "./builder";
import { CatalogSnapshot } from "./snapshot";
import { ConfigProfile } from "@/models/ConfigProfile";
import { setChangeCapture, latestChange, pruneChanges, listChangesSince, changesSince, waitingChanges, isWorthAFile, peopleChangedSince, FILE_AGE_MS } from "./changes";
import { xtreamCacheKeyVersion } from "@/services/xtreamCache";
import { besideHeavyTurns, inHeavyTurn } from "@/infra/heavyTurn";
import { listSnapshotFiles, readSnapshotFile, readSnapshotHeader, writeSnapshotFile, type FileHeader } from "./format";
import { buildSnapshotInProcess, processBuildRunning, rustBuildProgram, stopProcessBuild, type ProcessBuildOutput } from "./buildProcess";

/** content_meta columns the snapshot holds (bookkeeping timestamps left out). */
export const COPY_COLUMNS: ColumnSpec[] = [
  ...["id", "type", "name", "trimmedName", "year", "groupKey", "originalLanguage", "poster", "backdrop", "backdropHd",
    "logo", "portalCategoryId", "cast", "director", "overview", "imdbId", "rtRating", "tagline", "ageRating", "studios",
    "collection", "originalTitle", "premiered", "writers", "trailerKey", "source", "artLocked"]
    .map((name) => ({ name, kind: "text" as const })),
  { name: "enrichedAt", kind: "date" }, // epoch ms: 132k distinct timestamps cost 3.8 MB as text
  ...["tmdbId", "isRepresentative", "rating", "ratingCount", "imdbRating", "imdbVotes", "metascore", "runtime"]
    .map((name) => ({ name, kind: "num" as const })),
];

const DIR = () => path.join(dataDir, "catalog");
const POLL_MS = 5_000;
const QUIET_MS = 60_000;
const MIN_REBUILD_MS = 10 * 60_000;
/** The most a build takes: a profile changed this long before a file was finished may not be the file's. */
const BUILD_LIMIT_MS = 10 * 60_000;
/** A reader that finds no file starts a build at most this often. */
const RETRY_BUILD_MS = 60_000;

let current: CatalogSnapshot | null = null;
let building = false;
/** A rebuild asked for while one ran (the active profile changed meanwhile). */
let again: string | null = null;
let lastBuildAt = 0;
let pendingSince = 0;
/** The last build made no file: the next is due whatever changed. */
let owed = false;
/** The last count of the waiting changes: for this file, up to this change, made then. */
let weighed = { version: -1, upTo: -1, at: 0, isWorth: false };
const WEIGH_MS = 60_000;
let pollTimer: NodeJS.Timeout | null = null;
/** The highest change-log position seen (poll, catalogChanges, builds); null before any. */
let knownChange: number | null = null;
let lastStatus: Record<string, unknown> = {};
/** Per category list cache key: the xtreamCache write version the current snapshot holds. */
let listVersions = new Map<string, string>();
/** Child builds that failed in a row; two in a row and the worker is used until restart (setting `catalogBuild`). */
let childFailures = 0;
let childDisabled = false;
let childBuild = buildSnapshotInProcess;
/** Builds by the Rust program (`catalogBuild` = rust) that failed in a row; two, and Node's child builds until restart. */
let rustFailures = 0;
let saidNoRust = false;

/** The newest usable file: set only once it is complete on disk, so a version never exists without it. */
export interface KeptCatalog { version: number; builtAt: string; file: string; counts: Record<string, number>; bytes: number }
let kept: KeptCatalog | null = null;
/** Held on demand, with no usable file, and the last build made none. */
let noFile = false;
export const keptCatalog = (): KeptCatalog | null => kept;
export const keptCatalogVersion = (): number | null => kept?.version ?? null;
/** The newer of the kept file and the loaded snapshot (a loaded one whose file could not be written still counts). */
export function heldCatalog(): { version: number; bytes: number } | null {
  if (current && (!kept || current.version >= kept.version)) return { version: current.version, bytes: current.bytes };
  return kept ? { version: kept.version, bytes: kept.bytes } : null;
}
async function setKept(header: Pick<FileHeader, "version" | "builtAt" | "counts">, file: string): Promise<void> {
  const bytes = await import("fs").then((fs) => fs.promises.stat(file)).then((st) => st.size, () => 0);
  kept = { version: header.version, builtAt: header.builtAt, file, counts: header.counts, bytes };
  noFile = false;
  owed = false;
}

let holdAllowedOverride: boolean | null = null;
/** Tests: the front door is not there, so the hold setting is honoured on request. */
export function setHoldAllowedForTest(v: boolean | null): void { holdAllowedOverride = v; }
/** "onDemand" is honoured only behind the Rust front door, which answers from the file, and not with TLS. */
export function holdOnDemand(): boolean {
  return !!setting<boolean>("catalogSnapshot") && setting<string>("catalogHold") === "onDemand" && (holdAllowedOverride ?? (behindFrontDoor && !frontDoorTls));
}
/** The snapshot's data serves people search: loaded, or kept as a file that is loaded when asked. */
export function catalogHoldsPeople(): boolean {
  return !!setting<boolean>("catalogSnapshot") && (current !== null || kept !== null);
}

// One big thing at a time: a build, a snapshot load and an index build run one after another (FIFO).
let lockTail: Promise<unknown> = Promise.resolve();
let heavy = 0;
export function withHeavyLock<T>(fn: () => Promise<T>): Promise<T> {
  heavy++;
  const run = lockTail.then(fn);
  lockTail = run.then(() => undefined, () => undefined);
  return run.finally(() => { heavy--; });
}

let clock: () => number = Date.now;
/** Tests: the clock the idle drop reads. */
export function setCatalogClockForTest(fn: (() => number) | null): void { clock = fn ?? Date.now; }
const IDLE_MS = 5 * 60_000;
const IDLE_CHECK_MS = 30_000;
let lastUsed = 0;
let started = false;
let idleTimer: NodeJS.Timeout | null = null;
let inflight: Promise<void> | null = null;
let buildReason = "";
let lastBuildTry = 0;
let stoppedForRead = false;
let stoppedOnce = false;
let lastRunStopped = false;
/** Tests: replaces the child build. */
export function setChildBuildForTest(fn: typeof buildSnapshotInProcess): void { childBuild = fn; }

/** The change-log position last seen, for answer versions (infra/answerVersion.ts). */
export function knownCatalogChange(): number | null {
  return knownChange;
}

/** The snapshot in use, or null (off, or not built yet). Callers take it once per request. */
export function catalogSnapshot(): CatalogSnapshot | null {
  return current;
}

// Holds only whether start-up is done: a promise keeps its value for good, and holding the first
// snapshot there kept its ~200 MB alive through every rebuild (and handed readers that old one).
let markReady: () => void = () => undefined;
const ready = new Promise<void>((resolve) => { markReady = resolve; });

/** Resolves once start-up has a snapshot (from its file or a first build) with the CURRENT one,
 *  or null when it is off or could not be built; readers wait on it instead of building the
 *  views it replaces. */
export function catalogReady(): Promise<CatalogSnapshot | null> {
  return ready.then(() => current);
}

/** Readers that keep something made from a snapshot drop it here when a new one replaces it,
 *  so the old one can be freed at once instead of when they are next used. */
const swapListeners: (() => void)[] = [];
export function onCatalogSwap(fn: () => void): void {
  swapListeners.push(fn);
}
function swapped(): void {
  changeState = null;
  for (const fn of swapListeners) fn();
}

/** Keys written after the snapshot was built, per log table ("title", "tags", "person"...). */
export interface CatalogChanges {
  snap: CatalogSnapshot;
  /** Per log table: key -> the sequence number of its latest change. */
  keys: Map<string, Map<string, number>>;
  /** Highest sequence number seen. */
  seq: number;
  has(tbl: string, key: string): boolean;
}

let changeState: { snap: CatalogSnapshot; seq: number; keys: Map<string, Map<string, number>> } | null = null;
let changeSync: Promise<void> | null = null;

/**
 * What changed since the current snapshot: one indexed read of the change log per call,
 * returning only rows newer than the last call, so a write made a moment ago is seen
 * (readers serve those keys from the database). Null when there is no snapshot.
 */
export async function catalogChanges(): Promise<CatalogChanges | null> {
  const snap = current;
  if (!snap) return null;
  if (!changeState || changeState.snap !== snap) changeState = { snap, seq: snap.version, keys: new Map() };
  const state = changeState;
  // Concurrent requests share one read; a request arriving after it started reads again, so
  // it never misses a write it made before asking.
  const read = (async () => {
    if (changeSync) await changeSync.catch(() => undefined);
    for (;;) {
      const rows = await changesSince(sequelize, state.seq);
      for (const r of rows) {
        let byKey = state.keys.get(r.tbl);
        if (!byKey) state.keys.set(r.tbl, (byKey = new Map()));
        byKey.set(r.key, r.seq);
        if (r.seq > state.seq) state.seq = r.seq;
      }
      if (rows.length < 5000) break; // changesSince returns at most 5000 rows per call
    }
    if (knownChange === null || state.seq > knownChange) knownChange = state.seq;
  })();
  changeSync = read;
  await read;
  if (changeSync === read) changeSync = null;
  return { snap, keys: state.keys, seq: state.seq, has: (tbl, key) => !!state.keys.get(tbl)?.has(key) };
}

/** The cache list under `key`, at cache version `version`, is the one in the snapshot. */
export function listMatchesSnapshot(key: string, version: string): boolean {
  return listVersions.get(key) === version;
}

/** A changed list was read and found equal to the snapshot's (a refresh that changed nothing). */
export function markListMatches(snap: CatalogSnapshot, key: string, version: string): void {
  if (snap === current) listVersions.set(key, version);
}

const listKeyOf = (type: "movie" | "series", id: string) => (type === "movie" ? `vod_streams_${id}` : `series_list_${id}`);

/** Versions of the snapshot's lists, read before its data: a write after this reads as a change. */
function snapshotListKeys(snap: CatalogSnapshot): string[] {
  const keys: string[] = [];
  for (let c = 0; c < snap.listCategoryCount; c++) { const cat = snap.listCategory(c); keys.push(listKeyOf(cat.type, cat.id)); }
  return keys;
}

export function catalogStatus(): Record<string, unknown> {
  return { enabled: !!setting<boolean>("catalogSnapshot"), version: heldCatalog()?.version ?? null, loaded: current !== null, ...lastStatus };
}

async function genreIds(type: "movie" | "series"): Promise<string[]> {
  const { getActiveProfileId } = await import("@/routes/stalkerV2/shared");
  const genres = await readGenres(type, await getActiveProfileId());
  return genres.map((g: any) => String(g.id)).filter((id: string) => id && id !== "*");
}

/** Every snapshot file but the one just written (older ones, and ones from before the change log restarted). */
async function removeOtherSnapshots(keep: string): Promise<void> {
  const fsp = (await import("fs")).promises;
  for (const old of await listSnapshotFiles(DIR())) if (path.basename(old.file) !== path.basename(keep)) await fsp.rm(old.file, { force: true });
}

/** Setting `catalogBuild`. Its default is the Rust program; an install without one builds in the worker. */
function buildMode(): string {
  if (settingSource("catalogBuild") === "default" && !rustBuildProgram()) return "worker";
  return setting<string>("catalogBuild");
}

/** For the log: whether the snapshot is held. Its buffer came from a worker, so node's own figures leave it out. */
export function catalogHeldText(): string {
  if (!setting<boolean>("catalogSnapshot")) return "catalog copy off";
  const how = holdOnDemand() ? "on demand" : "always";
  return `catalog copy held ${how}, ${current ? `loaded (${Math.round(current.bytes / 1048576)} MB, not in these figures but the resident one)` : "not loaded"}`;
}

/** Lets go of the loaded snapshot (and, through the swap listeners, everything made from it). */
function dropCurrent(): void {
  current = null;
  listVersions = new Map();
  swapped();
}

/**
 * Builds a new snapshot (in a worker thread, or a child process of Node or Rust: setting `catalogBuild`), saves it
 * and, when the snapshot is held always, swaps it in. Held on demand, the build first drops a
 * loaded snapshot and the finished file is only recorded (`kept`), never loaded here.
 * One build at a time; the work runs under the heavy lock.
 */
export function rebuildCatalogSnapshot(reason: string): Promise<void> {
  if (versionByRust()) return Promise.resolve(); // the front door builds (rust/crates/upkeep/src/catalog_keeper.rs)
  if (building) return inflight ?? Promise.resolve();
  building = true;
  buildReason = reason;
  pendingSince = 0;
  owed = true; // until its file is there (setKept)
  lastBuildTry = Date.now();
  // Not in line: the poll stood there already, and for anything else a viewer may be waiting. It has a place of
  // its own, also the one that follows it (`again`), which outlives the poll's turn.
  const p: Promise<void> = besideHeavyTurns("the catalog build", () => withHeavyLock(() => runBuild(reason))).finally(() => {
    building = false;
    buildReason = "";
    if (inflight === p) inflight = null;
    if (!lastRunStopped) stoppedOnce = false;
    lastRunStopped = false;
    stoppedForRead = false;
    if (!noFile && holdOnDemand() && !kept && !current) {
      noFile = true;
      logger.warn("[catalog] there is no catalog file and none could be made; requests are answered from the lists until there is one");
    }
    applyHold();
    if (again) { const r = again; again = null; void rebuildCatalogSnapshot(r); }
  });
  inflight = p;
  return p;
}

async function runBuild(reason: string): Promise<void> {
  const t0 = Date.now();
  const rss0 = process.memoryUsage().rss;
  let peak = rss0;
  const sampler = setInterval(() => { peak = Math.max(peak, process.memoryUsage().rss); }, 50);
  sampler.unref?.();
  try {
    const onDemand = holdOnDemand();
    if (onDemand && current) dropCurrent(); // a build first drops a snapshot loaded on demand
    const genres = { movie: await genreIds("movie"), series: await genreIds("series") };
    // Recorded before the build opens its read transaction (a worker's or a child's, which starts
    // after this line): a list written after this point has a newer version and is read from the
    // cache until the next rebuild.
    const versions = new Map<string, string>();
    for (const type of ["movie", "series"] as const) for (const id of genres[type]) versions.set(listKeyOf(type, id), xtreamCacheKeyVersion(listKeyOf(type, id)));
    if (buildMode() !== "worker" && !childDisabled) {
      await rebuildInChild(reason, genres, versions, t0, () => Math.round((peak - rss0) / 1048576), onDemand);
      return;
    }
    const out = await buildSnapshot({
      dbPath: databasePath,
      copyColumns: COPY_COLUMNS,
      genres,
    });
    const builtAt = new Date().toISOString();
    const swapStart = performance.now();
    let bytes = 0;
    if (onDemand) {
      for (const sec of Object.values(out.sections)) bytes += sec.byteLength;
    } else {
      current = new CatalogSnapshot(out.version, builtAt, out.counts, out.sections);
      swapped();
      listVersions = versions;
      bytes = current.bytes;
    }
    if (knownChange === null || out.version > knownChange) knownChange = out.version;
    const swapMs = performance.now() - swapStart;
    lastBuildAt = Date.now();
    const mb = bytes / 1048576;
    lastStatus = {
      builtAt, reason, build: "worker", buildMs: lastBuildAt - t0, readMs: out.readMs, swapMs: Math.round(swapMs * 10) / 10,
      peakMbOverStart: Math.round((peak - rss0) / 1048576), workerHeapMb: out.heapMb, stages: out.stages, sizeMb: Math.round(mb * 10) / 10, counts: out.counts,
    };
    logger.info(
      `[catalog] snapshot v${out.version} (${reason}): ${out.counts.copies} copies, ${out.counts.people} people, ${out.counts.credits} credits, ` +
      `${out.counts.listItems} list entries, ${out.counts.strings} distinct strings; ${mb.toFixed(1)} MB; built in ${lastBuildAt - t0} ms ` +
      `(worker heap ${out.heapMb} MB, peak +${lastStatus.peakMbOverStart} MB, swap ${lastStatus.swapMs} ms${onDemand ? ", not kept in memory" : ""})`,
    );
    // Saved without blocking; the older files are removed after the new one is complete.
    const file = await writeSnapshotFile(DIR(), { version: out.version, builtAt, checksum: out.checksum, counts: out.counts }, out.sections);
    await setKept({ version: out.version, builtAt, counts: out.counts }, file);
    await removeOtherSnapshots(file);
    logger.info(`[catalog] saved ${path.basename(file)}`);
    await pruneChanges(sequelize).catch(() => undefined);
  } catch (e: any) {
    logger.warn(`[catalog] snapshot build failed (${reason}); keeping the previous one: ${e?.message ?? e}`);
  } finally {
    clearInterval(sampler);
  }
}

/**
 * The build by the Rust program, or null: this install has none, or it failed (then Node's child
 * builds now, in the same turn). Throws only when it was stopped for a reader.
 */
async function rustBuild(reason: string, input: BuildInput): Promise<ProcessBuildOutput | null> {
  if (buildMode() !== "rust" || rustFailures >= 2) return null;
  if (!rustBuildProgram()) {
    if (!saidNoRust) logger.info("[catalog] no Rust server in front here; Node builds the snapshot, in its own process");
    saidNoRust = true;
    return null;
  }
  let file = "";
  try {
    const out = await childBuild(input, DIR(), { rust: true });
    file = out.file;
    const header = await readSnapshotHeader(file);
    if (header.version !== out.version || header.checksum !== out.checksum) throw new Error("the file is not the one the program reported");
    rustFailures = 0;
    return out;
  } catch (e: any) {
    if (file) await (await import("fs")).promises.rm(file, { force: true }).catch(() => undefined);
    if (stoppedForRead) throw e;
    rustFailures++;
    logger.warn(`[catalog] build in Rust failed (${reason}, ${rustFailures} in a row); Node builds${rustFailures >= 2 ? " until restart" : ""}: ${e?.message ?? e}`);
    return null;
  }
}

/**
 * The child-process build: the child writes the finished file. Held always, it is then loaded from
 * there; held on demand, only its header is read and recorded (the sections never come here). Any
 * failure keeps the previous snapshot and logs one line; the second in a row switches to the worker
 * until restart. A child stopped on purpose for a reader (stopRoutineBuildForRead) is no failure.
 * `versions` was recorded by the caller before this runs, hence before the child opens its read
 * transaction: a list written after that has a newer cache version than the one recorded, so it
 * reads as changed and is served from the cache until the next rebuild.
 */
async function rebuildInChild(reason: string, genres: { movie: string[]; series: string[] }, versions: Map<string, string>, t0: number, peakMb: () => number, onDemand: boolean): Promise<void> {
  let file = "", done = false;
  try {
    const input: BuildInput = { dbPath: databasePath, copyColumns: COPY_COLUMNS, genres };
    const byRust = await rustBuild(reason, input);
    const out = byRust ?? (await childBuild(input, DIR()));
    file = out.file;
    let header: Pick<FileHeader, "version" | "builtAt" | "counts" | "checksum">;
    let bytes = 0;
    const swapStart = performance.now();
    if (onDemand) {
      header = await readSnapshotHeader(file);
      bytes = (await import("fs").then((fs) => fs.promises.stat(file))).size;
    } else {
      const loaded = await readSnapshotFile(file);
      header = loaded.header;
      if (header.version !== out.version || header.checksum !== out.checksum) throw new Error("the file is not the one the child reported");
      current = new CatalogSnapshot(header.version, header.builtAt, header.counts, loaded.sections);
      swapped();
      listVersions = versions;
      bytes = current.bytes;
    }
    if (header.version !== out.version || header.checksum !== out.checksum) throw new Error("the file is not the one the child reported");
    done = true;
    await setKept(header, file);
    if (knownChange === null || header.version > knownChange) knownChange = header.version;
    const swapMs = Math.round((performance.now() - swapStart) * 10) / 10;
    childFailures = 0;
    lastBuildAt = Date.now();
    const mb = bytes / 1048576;
    lastStatus = {
      builtAt: header.builtAt, reason, build: byRust ? "rust" : "process", buildMs: lastBuildAt - t0, readMs: out.readMs, swapMs,
      peakMbOverStart: peakMb(), workerHeapMb: out.heapMb, stages: out.stages, sizeMb: Math.round(mb * 10) / 10, counts: out.counts,
    };
    logger.info(
      `[catalog] snapshot v${header.version} (${reason}, ${byRust ? "Rust" : "child"} process): ${out.counts.copies} copies, ${out.counts.people} people, ${out.counts.credits} credits, ` +
      `${out.counts.listItems} list entries, ${out.counts.strings} distinct strings; ${mb.toFixed(1)} MB; built in ${lastBuildAt - t0} ms ` +
      `(child ${byRust ? "peak" : "heap"} ${out.heapMb} MB, this process peak +${lastStatus.peakMbOverStart} MB, ${onDemand ? "kept as a file" : `load ${swapMs} ms`})`,
    );
    logger.info(`[catalog] saved ${path.basename(file)}`);
    await removeOtherSnapshots(file);
    await pruneChanges(sequelize).catch(() => undefined);
  } catch (e: any) {
    // A file that did not check out is removed; one already recorded stays.
    if (file && !done) await (await import("fs")).promises.rm(file, { force: true }).catch(() => undefined);
    if (stoppedForRead) {
      stoppedForRead = false;
      lastRunStopped = true;
      // No `again` here: the next build would start before the reader gets the lock. The poll sees the
      // changes still pending and starts it again.
      logger.info(`[catalog] build (${reason}) stopped for a request that needs the snapshot; the poll starts it again`);
      return;
    }
    childFailures++;
    logger.warn(`[catalog] child build failed (${reason}, ${childFailures} in a row); keeping the previous snapshot: ${e?.message ?? e}`);
    if (childFailures >= 2) { childDisabled = true; logger.warn("[catalog] two child builds failed in a row; building in a worker until restart"); }
  }
}

const ROUTINE_REASONS = new Set(["changes"]);
/** A request waits for the snapshot (or for Discover's index, under the same lock) while a routine build runs:
 *  that build is stopped, once (the next one runs through). */
export function stopRoutineBuildForRead(): void {
  if (!building || !ROUTINE_REASONS.has(buildReason) || !processBuildRunning() || stoppedOnce) return;
  stoppedOnce = true;
  stoppedForRead = true;
  stopProcessBuild();
}

/** Loads the snapshot from the kept file into `current` (the caller holds the heavy lock). */
async function installFromFile(file: string, atStart: boolean): Promise<FileHeader> {
  const t0 = Date.now();
  const { header, sections } = await readSnapshotFile(file);
  const loaded = new CatalogSnapshot(header.version, header.builtAt, header.counts, sections);
  // Versions first, then the log: a list written in between is caught by one or the other.
  const versions = new Map<string, string>();
  for (const key of snapshotListKeys(loaded)) versions.set(key, xtreamCacheKeyVersion(key));
  for (const key of await listChangesSince(sequelize, header.version)) versions.delete(key);
  current = loaded;
  swapped();
  listVersions = versions;
  knownChange = Math.max(knownChange ?? 0, header.version, await latestChange(sequelize));
  if (atStart) {
    lastBuildAt = Date.now();
    lastStatus = { loadedFrom: path.basename(file), loadMs: Date.now() - t0, sizeMb: Math.round(loaded.bytes / 104857.6) / 10, counts: header.counts };
  }
  logger.info(`[catalog] loaded ${path.basename(file)} in ${Date.now() - t0} ms${atStart ? "" : " (on demand)"}`);
  return header;
}

/**
 * The snapshot for a reader that needs its data ("All" pages, people search). Held always: the
 * loaded one. Held on demand: loaded now if it is not (one shared load, under the heavy lock) and
 * dropped after 5 idle minutes; a first build or a profile switch in progress is waited for, and a
 * routine build is stopped once. A file that fails its checks is removed and rebuilt once, then
 * the load is tried again. Null when the snapshot is off, or there is none and none could be made (a
 * full disk): the caller then answers without it (the union, the people index); the poll tries again.
 */
export async function loadCatalog(): Promise<CatalogSnapshot | null> {
  await ready;
  // Switched on without a restart: nothing was started (no change log), so no version exists yet.
  if (!setting<boolean>("catalogSnapshot") || !started) return null;
  lastUsed = clock();
  if (current) return current;
  if (noFile && holdOnDemand()) return null; // a viewer does not wait for the next try
  stopRoutineBuildForRead();
  const onDemand = holdOnDemand();
  if (inflight && (onDemand || kept)) await inflight;
  if (current) return current;
  if (!kept && onDemand && Date.now() - lastBuildTry >= RETRY_BUILD_MS) await rebuildCatalogSnapshot("no file");
  for (let attempt = 0; attempt < 2 && kept; attempt++) {
    try {
      // The snapshot is taken inside the lock callback: once the lock is released it may be dropped again.
      const got: { snap: CatalogSnapshot | null } = { snap: null };
      await withHeavyLock(async () => {
        if (!current && kept) await installFromFile(kept.file, false);
        got.snap = current;
        if (got.snap) lastUsed = clock();
      });
      if (got.snap) return got.snap;
    } catch (e: any) {
      // Only a file that is bad (gone, wrong format, checksum) is given up; any other error (memory,
      // database) is the caller's, and the file stays.
      if (!BAD_FILE.test(String(e?.message ?? e))) throw e;
      // The version must not outlive a file that cannot be read: forget it, rebuild once.
      const bad = kept?.file;
      kept = null;
      logger.warn(`[catalog] kept snapshot not usable (${e?.message ?? e}); building a new one`);
      if (bad && !versionByRust()) await import("fs").then((fs) => fs.promises.rm(bad, { force: true })).catch(() => undefined);
      if (attempt === 0) await rebuildCatalogSnapshot("file unusable");
    }
  }
  return current;
}

/** Errors that mean the snapshot file itself is bad (see readSnapshotFile / readSnapshotHeader). */
const BAD_FILE = /ENOENT|not a snapshot file|snapshot format|checksum mismatch|cut short|header too large|unknown section type|JSON/i;

/** Held on demand and unused for 5 minutes: lets the loaded snapshot go. Called by a timer. */
export function checkCatalogIdle(): void {
  if (!current || !kept || !holdOnDemand() || building || heavy > 0) return; // without a file it could not come back
  if (clock() - lastUsed < IDLE_MS) return;
  dropCurrent();
  logger.info("[catalog] snapshot not used for 5 minutes; dropped from memory (the file stays)");
}

/** The hold setting changed (or a build ended): drop what on demand does not keep, or load what always keeps. */
function applyHold(): void {
  if (!started || building || !setting<boolean>("catalogSnapshot")) return;
  if (holdOnDemand()) {
    if (current && kept) { dropCurrent(); logger.info("[catalog] snapshot held on demand now; dropped from memory"); }
  } else if (!current && kept) {
    void loadCatalog().catch((e) => logger.warn(`[catalog] loading the snapshot failed: ${e?.message ?? e}`));
  }
}
onSettingChange((key) => { if (key === "catalogHold") applyHold(); });

/**
 * Rebuilds now, or right after the build that is running: for a change no table shows, such as
 * the active profile (the snapshot holds the active profile's categories).
 */
export function rebuildCatalogSoon(reason: string): void {
  if (versionByRust()) { void noteVersion("profile"); return; }
  if (!setting<boolean>("catalogSnapshot") || !heldCatalog()) return;
  if (building) { again = reason; return; }
  void rebuildCatalogSnapshot(reason);
}

/** A routine build is in line behind other heavy work (infra/heavyTurn.ts). Not `building`: a viewer's load,
 *  or a build that cannot wait, goes ahead of it. */
let inLine = false;

/** Whether people search and the People tab (made from the snapshot) are behind the database. */
export async function peopleBehind(): Promise<boolean> {
  const held = heldCatalog();
  return !!held && peopleChangedSince(sequelize, held.version);
}

/** Whether the changes up to `newest` are worth a new file now. */
async function isBuildDue(newest: number, now: number): Promise<boolean> {
  if (owed || !kept || now - Date.parse(kept.builtAt) >= FILE_AGE_MS) return true;
  const { version, counts } = kept;
  if (weighed.version !== version || (weighed.upTo !== newest && now - weighed.at >= WEIGH_MS)) {
    try {
      weighed = { version, upTo: newest, at: now, isWorth: isWorthAFile(await waitingChanges(sequelize, version), counts) };
    } catch { return false; } // looked at again in 5 s
  }
  return weighed.isWorth;
}

async function poll(): Promise<void> {
  if (building) return;
  let v: number;
  try { v = await latestChange(sequelize); } catch { return; }
  if (knownChange === null || v > knownChange) knownChange = v;
  if (versionByRust()) return;
  const held = heldCatalog();
  if (held && v <= held.version) { pendingSince = 0; return; }
  const now = Date.now();
  if (!pendingSince) pendingSince = now;
  // Rebuild once changes have waited a minute, not more often than every 10 min, and only when it is worth it.
  if (inLine || now - pendingSince < QUIET_MS || now - lastBuildAt < MIN_REBUILD_MS) return;
  if (!(await isBuildDue(v, now)) || inLine || building) return;
  inLine = true;
  const seen = lastBuildAt;
  try {
    // Another build may have come and gone while this one stood in line.
    await inHeavyTurn("the catalog build", async () => { if (lastBuildAt === seen) await rebuildCatalogSnapshot("changes"); });
  } finally {
    inLine = false;
  }
}
/** Tests: one look, as the timer does. */
export const pollCatalogForTest = poll;

/** GET /catalog/held: the newest snapshot file the front door tried to open, and whether it could. */
export interface HeldByFront { file: string; bytes: number; modifiedMs: number; ok: boolean; error?: string }
const HELD_CHECK_MS = 30_000;
/** A build made because Rust refused a file; no second one until Rust has opened a file. */
let rebuiltForFront = false;
let stillRefused = "";

/**
 * Rust checks the file's data when it opens it; held on demand this server reads only the header,
 * so a damaged file would leave the catalog's requests here unnoticed. A refused file is built
 * again, once: when Rust refuses that one too, the next build is an ordinary one (after changes).
 */
export async function checkHeldByFront(ask: () => Promise<HeldByFront | null> = () => frontDoorCall("GET", "/catalog/held")): Promise<void> {
  if (building || !kept) return;
  let said: HeldByFront | null;
  try { said = await ask(); } catch { return; } // asked again at the next look
  if (!said || building || !kept || said.file !== path.basename(kept.file)) return;
  if (said.ok === true) { rebuiltForFront = false; stillRefused = ""; return; }
  if (said.ok !== false) return;
  // The file as it is now, not one it replaced under the same name (a rebuild of the same version).
  const file = kept.file;
  const now = await import("fs").then((fs) => fs.promises.stat(file)).catch(() => null);
  if (!now || building || now.size !== said.bytes || Math.abs(now.mtimeMs - said.modifiedMs) > 2) return;
  if (rebuiltForFront) {
    const which = `${said.file}:${said.modifiedMs}`;
    if (stillRefused !== which) logger.warn(`[catalog] the front door cannot open the rebuilt ${said.file} either (${said.error ?? "no reason given"}); it stays until the catalog changes`);
    stillRefused = which;
    return;
  }
  rebuiltForFront = true;
  logger.warn(`[catalog] the front door cannot open ${said.file} (${said.error ?? "no reason given"}); building it again`);
  await rebuildCatalogSnapshot("file unusable");
}

/** The front door made a new file (or has none): the one that is read from here on. Held always, it is loaded. */
export async function keptByFront(file: string | null): Promise<void> {
  try { await takeFromFront(file); } finally { markReady(); }
}

async function takeFromFront(file: string | null): Promise<void> {
  if (!file) { kept = null; return; }
  try {
    const header = await readSnapshotHeader(file);
    // A rebuild that no change asked for (a profile switch) writes the same name again.
    if (kept?.file === file && kept.builtAt === header.builtAt) return;
    await setKept(header, file);
  } catch (e: any) {
    logger.warn(`[catalog] the front door's file is not readable here: ${e?.message ?? e}`);
    return;
  }
  if (current && current.builtAt !== kept?.builtAt) {
    // Held always, the new one takes its place; else it goes, and the next reader loads it.
    if (holdOnDemand()) dropCurrent();
    else await withHeavyLock(async () => { await installFromFile(file, false); });
  } else applyHold();
}

/** Called once after start. Off: removes the change log and its triggers. */
export async function startCatalogSnapshot(): Promise<void> {
  const on = !!setting<boolean>("catalogSnapshot");
  if (versionByRust()) {
    // The log, the triggers and the files are the front door's (`keptByFront`); here they are read.
    if (!on) { markReady(); return; }
    started = true;
    applyHold();
    idleTimer = setInterval(checkCatalogIdle, IDLE_CHECK_MS);
    idleTimer.unref?.();
    pollTimer = setInterval(() => void poll(), POLL_MS);
    pollTimer.unref?.();
    return;
  }
  try {
    await setChangeCapture(sequelize, on);
    if (on) await loadOrBuild();
  } finally {
    markReady();
  }
  if (!on) return;
  started = true;
  idleTimer = setInterval(checkCatalogIdle, IDLE_CHECK_MS);
  idleTimer.unref?.();
  // A file older than the database is served (lists are checked per request, see views.ts); the
  // poll builds a current one, MIN_REBUILD_MS after the load at the earliest.
  pollTimer = setInterval(() => void poll(), POLL_MS);
  pollTimer.unref?.();
  if (behindFrontDoor && !frontDoorTls) setInterval(() => void checkHeldByFront(), HELD_CHECK_MS).unref?.();
}

async function loadOrBuild(): Promise<void> {
  const dbVersion = await latestChange(sequelize);
  // A file newer than the database is from before the change log restarted: not usable (the build removes it).
  const saved = (await listSnapshotFiles(DIR())).find((f) => f.version <= dbVersion);
  if (saved) {
    const t0 = Date.now();
    try {
      if (holdOnDemand()) {
        // Only the header: the front door checks the file's data when it opens it.
        const header = await readSnapshotHeader(saved.file);
        await setKept(header, saved.file);
        knownChange = Math.max(knownChange ?? 0, header.version, dbVersion);
        lastBuildAt = Date.now();
        lastStatus = { loadedFrom: path.basename(saved.file), loadMs: Date.now() - t0, counts: header.counts, loaded: false };
        logger.info(`[catalog] kept ${path.basename(saved.file)} (v${header.version}, not loaded; database at v${dbVersion})`);
      } else {
        const header = await installFromFile(saved.file, true);
        await setKept(header, saved.file);
      }
    } catch (e: any) {
      logger.warn(`[catalog] saved snapshot not usable (${e?.message ?? e}); building a new one`);
    }
  }
  if (!kept && !current) await rebuildCatalogSnapshot("start");
  // Of another profile, or it may be: served while its own is built at once.
  else if (kept && (await profileChangedSince(kept.builtAt))) void rebuildCatalogSnapshot("profile switch");
}

/** The file does not say whose categories it holds: whether the active profile was chosen or changed after its build began. */
async function profileChangedSince(builtAt: string): Promise<boolean> {
  const active = await ConfigProfile.findOne({ where: { isActive: true }, attributes: ["id", "updatedAt"] });
  return !!active && new Date(active.updatedAt).getTime() + BUILD_LIMIT_MS > Date.parse(builtAt);
}
