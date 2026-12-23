// TMDB artwork cached on our own disk (the plan's "metadata folder"): the apps load
//   <origin>/api/images/tmdb/<size>/<file>
// and the server fetches each image from TMDB once, keeps it in the cache folder and serves
// it from there with a one-year cache header. Faster after the first view, works when TMDB
// is slow or unreachable for images already seen, and viewers' addresses never reach TMDB.
//
// Settings: imageCacheFolder (default <data folder>/image-cache, a NAS folder is a good
// choice), imageCacheGb (size cap, default 200 (the owner's choice; lower it in Admin on a small disk); 0 turns caching off and the apps load TMDB
// directly as before). A nightly job removes the least recently used images above the cap.
//
// One stored copy per image (owner, 2026-10-22: "no repetition"): whatever size an app asks
// for, the server keeps and sends one of two: w500 for posters, photos and other small art
// (w45...w500, h632), w1280 for backdrops (w780, w1280, original). Before, the same poster
// could sit in the folder at w185, w342 and w500, a backdrop at w780, w1280 and original
// (62 of ~760 images on 2026-10-22). Apps scale the image to the view, so w500 for a w185
// face or w1280 for a w780 card looks the same; it costs a little more on the LAN only. The
// nightly job removes copies left in the other size folders.

import crypto from "crypto";
import fs from "fs";
import path from "path";
import axios from "axios";
import { setting } from "@/config/settings";
import { dataDir } from "@/infra/paths";
import { logger } from "@/infra/logger";
import { behindFrontDoor, frontDoorCall } from "@/infra/frontDoor";

const SIZES = new Set(["w45", "w92", "w154", "w185", "w300", "w342", "w500", "w780", "w1280", "h632", "original"]);
const FILE_RE = /^[A-Za-z0-9_-]{4,80}\.(jpg|jpeg|png|svg|webp)$/;
const TMDB_RE = /^https?:\/\/image\.tmdb\.org\/t\/p\/([a-z0-9]+)\/([A-Za-z0-9_-]+\.[a-z]+)$/i;

/** The nightly clean-up is done by the Rust front door (rust/crates/upkeep/src/cleanup.rs), unless RUST_LEAVE names `small`. */
export const frontCleansUp = behindFrontDoor && !(process.env.RUST_LEAVE || "").split(",").some((a) => a.trim() === "small");

export function imageCacheEnabled(): boolean {
  return Number(setting<number>("imageCacheGb")) > 0;
}

export function imageCacheFolder(): string {
  const configured = String(setting<string>("imageCacheFolder") || "").trim();
  return configured ? path.resolve(configured) : path.join(dataDir, "image-cache");
}

/** TMDB image URL -> our cached URL (absolute with `origin`); anything else unchanged. */
export function cachedTmdbUrl(url: string, origin?: string): string {
  if (!imageCacheEnabled()) return url;
  const m = TMDB_RE.exec(url);
  if (!m || !SIZES.has(m[1]) || !FILE_RE.test(m[2])) return url;
  return `${origin ?? ""}/api/images/tmdb/${m[1]}/${m[2]}`;
}

export function validCacheRequest(size: string, file: string): boolean {
  return SIZES.has(size) && FILE_RE.test(file);
}

/** The size actually kept for a requested size (one copy per image, see the header). */
const LARGE_SIZES = new Set(["w780", "w1280", "original"]);
export function storedSize(size: string): "w500" | "w1280" {
  return LARGE_SIZES.has(size) ? "w1280" : "w500";
}
const STORED_DIRS = new Set(["w500", "w1280"]);
/** What a download that broke off adds to its image's name (saveInBackground, and rust/crates/media/src/image_cache.rs). */
const PART = String.raw`(?:\.[\d-]+\.[\d-]+\.part)?`;
/** A name as TMDB gives them, 27 letters and digits, small and capital: not a photo's (IMG_2041.jpg), a
 *  UUID or a checksum. The nightly job touches no other file (rust/crates/upkeep/src/cleanup.rs is_tmdb_name). */
const TMDB_NAME = new RegExp(String.raw`^(?=[^.]*[a-z])(?=[^.]*[A-Z])[A-Za-z0-9]{20,40}\.(?:jpg|jpeg|png|svg|webp)${PART}$`);
/** The SHA-1 of a portal image's address. */
const RELAY_NAME = new RegExp(`^[0-9a-f]{40}${PART}$`);

// Speed plan step 7. Every file call here is non-blocking: the folder can be on the NAS, and
// one blocking write to a disk waking from sleep froze the whole server (measured: 30
// requests finishing together at ~5,005 ms). The most-used images are also kept in memory
// (128 MB, least recently used goes first), so they never touch the disk at all.
// Kept modest: these Buffers live outside Node's heap cap, inside the container's 1 GB.
const MEM_MAX_BYTES = 64 * 1024 * 1024;
const MEM_MAX_ITEM = 2 * 1024 * 1024; // an "original" backdrop can be several MB: disk only
const mem = new Map<string, Buffer>();
let memBytes = 0;
const touched = new Map<string, number>(); // last "used" stamp written per file, for eviction

function memGet(key: string): Buffer | undefined {
  const b = mem.get(key);
  if (b) { mem.delete(key); mem.set(key, b); } // most recently used moves to the end
  return b;
}

function memPut(key: string, b: Buffer): void {
  if (b.length > MEM_MAX_ITEM || mem.has(key)) return;
  mem.set(key, b);
  memBytes += b.length;
  while (memBytes > MEM_MAX_BYTES) {
    const oldest = mem.keys().next().value;
    if (oldest === undefined) break;
    memBytes -= mem.get(oldest)!.length;
    mem.delete(oldest);
  }
}

/** Marks a file used (its mtime) at most once a day, for the nightly eviction job. */
function touch(key: string, target: string): void {
  const last = touched.get(key) ?? 0;
  if (Date.now() - last < 24 * 3600_000) return;
  if (touched.size > 100_000) touched.clear(); // bounded over a long run
  touched.set(key, Date.now());
  fs.promises.utimes(target, new Date(), new Date()).catch(() => {});
}

/** Saves a downloaded image without anyone waiting for the disk (never a half-written file). */
function saveInBackground(target: string, bytes: Buffer): void {
  const tmp = `${target}.${process.pid}.${Date.now()}.part`;
  fs.promises
    .mkdir(path.dirname(target), { recursive: true })
    .then(() => fs.promises.writeFile(tmp, bytes))
    .then(() => fs.promises.rename(tmp, target))
    .catch((e) => {
      logger.debug(`[images] could not save ${target}: ${e?.message ?? e}`);
      fs.promises.rm(tmp, { force: true }).catch(() => {});
    });
}

const inflight = new Map<string, Promise<Buffer | null>>();

/**
 * The image's bytes: from memory, else the cache folder, else TMDB (one download per image,
 * saved in the background). Null when TMDB has no such image or cannot be reached.
 */
export async function cachedImage(requested: string, file: string): Promise<Buffer | null> {
  const size = storedSize(requested);
  const key = `${size}/${file}`;
  const hit = memGet(key);
  if (hit) return hit;
  const running = inflight.get(key);
  if (running) return running;
  const target = path.join(imageCacheFolder(), size, file);
  const job = (async () => {
    try {
      const bytes = await fs.promises.readFile(target);
      touch(key, target);
      memPut(key, bytes);
      return bytes;
    } catch {
      /* not cached yet */
    }
    try {
      const res = await axios.get(`https://image.tmdb.org/t/p/${size}/${file}`, { responseType: "arraybuffer", timeout: 15000, maxContentLength: 25 * 1024 * 1024 });
      const bytes = Buffer.from(res.data);
      memPut(key, bytes);
      touched.set(key, Date.now());
      saveInBackground(target, bytes);
      return bytes;
    } catch (e: any) {
      logger.debug(`[images] could not fetch ${key}: ${e?.message ?? e}`);
      return null;
    }
  })().finally(() => inflight.delete(key));
  inflight.set(key, job);
  return job;
}

/**
 * Puts an image in the cache folder if it is not there yet, without keeping it in memory (a
 * background pre-fill must not push out what viewers are looking at). "cached" when it was
 * there already, "fetched" when downloaded, "missing" when TMDB has no such image or failed.
 */
export async function prefetchToDisk(requested: string, file: string): Promise<"cached" | "fetched" | "missing"> {
  if (!validCacheRequest(requested, file)) return "missing";
  const size = storedSize(requested);
  const target = path.join(imageCacheFolder(), size, file);
  try {
    await fs.promises.access(target);
    return "cached";
  } catch {
    /* not there yet */
  }
  try {
    const res = await axios.get(`https://image.tmdb.org/t/p/${size}/${file}`, { responseType: "arraybuffer", timeout: 15000, maxContentLength: 25 * 1024 * 1024 });
    saveInBackground(target, Buffer.from(res.data));
    return "fetched";
  } catch {
    return "missing";
  }
}

/** The TMDB size and file of an image.tmdb.org URL, or null. */
export function tmdbImageParts(url: string): { size: string; file: string } | null {
  const m = TMDB_RE.exec(url);
  return m ? { size: m[1], file: m[2] } : null;
}

/**
 * Nightly: first removes copies in size folders that are no longer kept (one copy per image),
 * then the least recently used images until the cache is under 90% of its cap.
 */
export async function evictImageCache(): Promise<string> {
  const gb = Number(setting<number>("imageCacheGb"));
  const capBytes = gb * 1024 ** 3;
  if (!(capBytes > 0)) return "image cache is off";
  const root = imageCacheFolder();
  if (frontCleansUp) {
    // Walking a large folder on a NAS takes a while: no short timeout.
    const { summary } = await frontDoorCall("POST", "/cleanup/images", { folder: root, gb }, 60 * 60 * 1000);
    return summary;
  }
  // Only this server's own files are counted and removed, and no link is followed: the setting may name
  // a folder with someone's photos. Non-blocking throughout: the folder can be on the NAS.
  type File = { p: string; size: number; mtime: number };
  const isOwnFolder = async (dir: string) => (await fs.promises.lstat(dir).catch(() => null))?.isDirectory() ?? false;
  const namesIn = async (dir: string) => ((await isOwnFolder(dir)) ? fs.promises.readdir(dir).catch(() => [] as string[]) : []);
  // Added one by one: a cache can hold more files than a call takes arguments.
  const filesIn = async (dir: string, ours: RegExp, found: File[] = []): Promise<File[]> => {
    for (const n of (await namesIn(dir)).filter((n) => ours.test(n))) {
      const st = await fs.promises.lstat(path.join(dir, n)).catch(() => null);
      if (st?.isFile()) found.push({ p: path.join(dir, n), size: st.size, mtime: st.mtimeMs });
    }
    return found;
  };
  // <size>/<file> for TMDB images; relay/<xx>/<hash> for portal images (one level deeper).
  const files: File[] = [];
  for (const size of STORED_DIRS) await filesIn(path.join(root, size), TMDB_NAME, files);
  // A TMDB size folder no longer kept (w185, w342, w780, original...): its images are
  // repeats of (or will be fetched again as) the w500 / w1280 copy.
  const retired: { dir: string; old: File[] }[] = [];
  for (const size of SIZES) if (!STORED_DIRS.has(size)) retired.push({ dir: path.join(root, size), old: await filesIn(path.join(root, size), TMDB_NAME) });
  const relay = path.join(root, "relay");
  let repeats = 0;
  // Nothing here is this server's: not even an empty folder goes.
  if (files.length || retired.some((r) => r.old.length) || await isOwnFolder(relay)) {
    for (const { dir, old } of retired) {
      for (const f of old) {
        try { await fs.promises.rm(f.p); repeats++; } catch { /* gone */ }
      }
      if (await isOwnFolder(dir)) await fs.promises.rmdir(dir).catch(() => {}); // only when nothing else is in it
    }
  }
  for (const sub of (await namesIn(relay)).filter((s) => /^[0-9a-f]{2}$/.test(s))) await filesIn(path.join(relay, sub), RELAY_NAME, files);
  let total = files.reduce((sum, f) => sum + f.size, 0);
  const repeatNote = repeats ? `${repeats} repeated copies removed; ` : "";
  if (total <= capBytes) return `${repeatNote}${(total / 1024 ** 3).toFixed(2)} GB of ${setting<number>("imageCacheGb")} GB used`;
  files.sort((a, b) => a.mtime - b.mtime);
  let removed = 0;
  for (const f of files) {
    if (total <= capBytes * 0.9) break;
    try { await fs.promises.rm(f.p); total -= f.size; removed++; } catch { /* gone */ }
  }
  return `${repeatNote}${removed} images removed, ${(total / 1024 ** 3).toFixed(2)} GB left`;
}

// ── Portal images (channel logos, posters of titles not on TMDB) ─────────────
// Relayed images were fetched from the portal on every request (apps kept them an hour), so
// every logo of every channel list went back to the portal again and again. They are kept
// like TMDB images now: memory, then <cache folder>/relay/, then the portal once. Images the
// portal does not have are remembered for 10 minutes, so a missing logo is not asked for on
// every page. The bytes are checked by the caller (an image, under the size cap) before
// they are kept.

const MISSING_FOR_MS = 10 * 60_000;
const missing = new Map<string, number>();
const relayInflight = new Map<string, Promise<Buffer | null>>();

export async function cachedRelayImage(url: string, fetchImage: () => Promise<Buffer | null>): Promise<Buffer | null> {
  const hash = crypto.createHash("sha1").update(url).digest("hex");
  const key = `relay/${hash}`;
  const hit = memGet(key);
  if (hit) return hit;
  const gone = missing.get(key);
  if (gone && Date.now() - gone < MISSING_FOR_MS) return null;
  const running = relayInflight.get(key);
  if (running) return running;
  const target = path.join(imageCacheFolder(), "relay", hash.slice(0, 2), hash);
  const job = (async () => {
    if (imageCacheEnabled()) {
      try {
        const bytes = await fs.promises.readFile(target);
        touch(key, target);
        memPut(key, bytes);
        return bytes;
      } catch {
        /* not cached yet */
      }
    }
    const bytes = await fetchImage();
    if (!bytes) {
      missing.set(key, Date.now());
      if (missing.size > 5000) missing.delete(missing.keys().next().value as string);
      return null;
    }
    missing.delete(key);
    memPut(key, bytes);
    if (imageCacheEnabled()) {
      touched.set(key, Date.now());
      saveInBackground(target, bytes);
    }
    return bytes;
  })().finally(() => relayInflight.delete(key));
  relayInflight.set(key, job);
  return job;
}
