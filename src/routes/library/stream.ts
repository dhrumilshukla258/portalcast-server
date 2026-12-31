import { keyframesFor, segmentsFor, playlistFor, segmentProcess } from "@/content/library/remux";
import { customArtPath } from "@/content/customArt";
import { validCacheRequest, cachedImage } from "@/content/imageCache";
import { svgHeaders } from "@/infra/sniffImage";
import { LocalItem } from "@/models/LocalItem";
import { verifyArt } from "@/content/library/art";
import { scaledArt, ART_WIDTHS } from "@/content/library/artSizes";
import { ASS_INPUT, startFfmpeg } from "@/infra/ffmpeg";
import { ServerRoute } from "@hapi/hapi";
import fs from "fs";
import path from "path";
import { MediaFile } from "@/models/MediaFile";
import { streamTokenFromRequest } from "@/services/StreamTokens";
import { recordFromRequest } from "@/services/SecurityEvents";
import { streamTracker } from "@/services/StreamTracker";
import { clientIp } from "@/infra/clientIp";
import { pathOf, placeOf } from "@/content/library/place";
import { jellyfinRelayedType, rewrittenPlaylist, partSignature, isPlaylistPart } from "@/content/library/jellyfinParts";
import { toVtt } from "@/content/subtitleText";
import { logger } from "@/infra/logger";
import { Readable } from "stream";
import crypto from "crypto";
import { promisify } from "util";
import {
  JELLYFIN_ROOT, jellyfinFetch, jellyfinIdsOf, jellyfinStreamPath, jellyfinSubtitlePath, jellyfinImagePath, jellyfinHlsPath,
} from "@/content/library/jellyfin";

// Local files, byte for byte (no transcoding), with seeking (HTTP range requests). The ?t=
// stream token names a file id; the path stays on the server. Token-gated like /api/proxy
// (exempt from the bearer check in server.ts), network-checked by streamTokenFromRequest.

const MIME: Record<string, string> = {
  ".mkv": "video/x-matroska", ".mp4": "video/mp4", ".m4v": "video/mp4", ".webm": "video/webm",
  ".mov": "video/quicktime", ".avi": "video/x-msvideo", ".ts": "video/mp2t", ".m2ts": "video/mp2t",
  ".mpg": "video/mpeg", ".mpeg": "video/mpeg", ".wmv": "video/x-ms-wmv", ".flv": "video/x-flv", ".3gp": "video/3gpp",
};
const CHUNK = 1024 * 1024;
const openFd = promisify(fs.open), statFd = promisify(fs.fstat);

// A player asks for a file in hundreds of byte ranges a minute: the file row and its
// checked path are kept for a few seconds instead of a database read and a look at every folder per range.
const RECENT_MS = 15_000;
const recentFiles = new Map<string, { at: number; value: { file: MediaFile; abs: string } }>();

function prune<T extends { at: number }>(m: Map<string, T>): void {
  if (m.size < 200) return;
  const now = Date.now();
  for (const [k, v] of m) if (now - v.at > RECENT_MS) m.delete(k);
}

/**
 * The local file a token names, or null. `abs` is the path to open, with every link followed; "" for a
 * Jellyfin file, and for one that is gone or not inside its library's folders (content/library/place.ts).
 */
export async function fileForToken(resource: string | undefined): Promise<{ file: MediaFile; abs: string } | null> {
  const m = /^local:(\d+)$/.exec(resource ?? "");
  if (!m) return null;
  const hit = recentFiles.get(m[1]);
  if (hit && Date.now() - hit.at < RECENT_MS) return hit.value;
  const file = await MediaFile.findByPk(Number(m[1]));
  if (!file || file.missingSince) return null;
  // A Jellyfin file has no path here: it is relayed from Jellyfin (relayJellyfin below).
  const value = { file, abs: file.root === JELLYFIN_ROOT ? "" : pathOf(await placeOf(file, [file.relPath], `file ${file.id}`)) };
  // Not one that is gone: its disk may be starting.
  if (!value.abs && file.root !== JELLYFIN_ROOT) return value;
  prune(recentFiles);
  recentFiles.set(m[1], { at: Date.now(), value });
  return value;
}

/**
 * A file opened to be sent, with its size; null when the disk or file is gone or it may not be read.
 * Opened before the answer begins: one that fails after that only breaks off. A plain descriptor, which
 * its stream closes.
 */
async function openFile(abs: string): Promise<{ fd: number; size: number } | null> {
  const fd = await openFd(abs, "r").catch(() => null);
  if (fd === null) return null;
  const st = await statFd(fd).catch(() => null);
  if (st?.isFile()) return { fd, size: st.size };
  fs.close(fd, () => {});
  return null;
}

/** Its bytes. The file is closed at the end, or when the client goes away, before the answer too. */
function sendFile(request: any, fd: number, part: { start?: number; end?: number; highWaterMark?: number } = {}): fs.ReadStream {
  const stream = fs.createReadStream("", { fd, ...part });
  request.raw.req.on("close", () => stream.destroy());
  if (request.raw.res.destroyed) stream.destroy();
  return stream;
}

function parseRange(header: string | undefined, size: number): { start: number; end: number } | null | "invalid" {
  if (!header) return null;
  const m = /^bytes=(\d*)-(\d*)$/.exec(header.trim());
  if (!m) return "invalid";
  let start: number, end: number;
  if (m[1] === "") {
    const suffix = Number(m[2]);
    if (!suffix) return "invalid";
    start = Math.max(0, size - suffix);
    end = size - 1;
  } else {
    start = Number(m[1]);
    end = m[2] === "" ? size - 1 : Math.min(Number(m[2]), size - 1);
  }
  if (start > end || start >= size) return "invalid";
  return { start, end };
}

/**
 * Relays a Jellyfin request to the client: status, length, range and type pass through, the
 * body is streamed, and the request to Jellyfin stops when the client goes away. The
 * Jellyfin address and key stay on this server.
 */
async function relayJellyfin(request: any, h: any, jfPath: string, opts: { range?: boolean; cache?: string; fallbackType?: string } = {}) {
  const ac = new AbortController();
  request.raw.req.on("close", () => ac.abort());
  const headers: Record<string, string> = {};
  if (opts.range && request.headers.range) headers.Range = String(request.headers.range);
  let res: Response;
  try {
    res = await jellyfinFetch(jfPath, { method: request.method === "head" ? "HEAD" : "GET", headers, signal: ac.signal });
  } catch (e: any) {
    if (!ac.signal.aborted) logger.warn(`[jellyfin] relay failed: ${e?.message ?? e}`);
    return h.response({ error: "Jellyfin is not reachable" }).code(502);
  }
  if (!res.ok) {
    await res.body?.cancel().catch(() => {});
    if (res.status === 416) return h.response().code(416).header("Content-Range", res.headers.get("content-range") ?? "bytes */0");
    return h.response({ error: res.status === 404 ? "Jellyfin no longer has this file" : "Jellyfin could not send this file" }).code(res.status === 404 ? 404 : 502);
  }
  const type = jellyfinRelayedType(res.headers.get("content-type") || opts.fallbackType);
  if (!type) {
    await res.body?.cancel().catch(() => {});
    return h.response({ error: "Jellyfin could not send this file" }).code(502);
  }
  const out = h.response(request.method === "head" || !res.body ? undefined : Readable.fromWeb(res.body as any)).code(res.status);
  for (const k of ["content-length", "content-range", "accept-ranges"]) {
    const v = res.headers.get(k);
    if (v) out.header(k, v);
  }
  out.type(type);
  if (/^image\/svg/i.test(type)) out.header("Content-Security-Policy", svgHeaders["Content-Security-Policy"]);
  out.header("Cache-Control", opts.cache ?? "private, no-store").header("Access-Control-Allow-Origin", "*");
  return out;
}

const IMAGE_MIME: Record<string, string> = { ".jpg": "image/jpeg", ".jpeg": "image/jpeg", ".png": "image/png", ".webp": "image/webp" };

export const localStreamRoutes: ServerRoute[] = [
  {
    // A Jellyfin file the browser cannot play: Jellyfin's own HLS transcode, relayed.
    method: "GET",
    path: "/api/local/jf/master.m3u8",
    handler: async (request, h) => {
      const entry = streamTokenFromRequest(request);
      const target = entry ? await fileForToken(entry.resource) : null;
      const ids = target?.file.root === JELLYFIN_ROOT ? jellyfinIdsOf(target.file.relPath) : null;
      if (!entry || !target || !ids) return h.response("Invalid or expired link").code(403);
      // One transcode session per token: Jellyfin keys its running transcode by it.
      const session = crypto.createHash("sha1").update(String((request.query as any).t)).digest("hex").slice(0, 32);
      const jfPath = jellyfinHlsPath(ids.itemId, ids.sourceId, session)!;
      let res: Response;
      try {
        res = await jellyfinFetch(jfPath, { signal: AbortSignal.timeout(60_000) });
      } catch {
        return h.response("Jellyfin is not reachable").code(502);
      }
      const list = res.ok ? rewrittenPlaylist(await res.text(), String((request.query as any).t), ids) : null;
      if (list === null) return h.response("Jellyfin could not prepare this file").code(502);
      streamTracker.touch("vod", clientIp(request), `local:${target.file.id}`, entry.userLabel, { kind: "movie", label: entry.label, category: entry.category });
      return h.response(list)
        .type("application/vnd.apple.mpegurl").header("Cache-Control", "no-store");
    },
  },
  {
    method: "GET",
    path: "/api/local/jf/part",
    handler: async (request, h) => {
      const entry = streamTokenFromRequest(request);
      const target = entry ? await fileForToken(entry.resource) : null;
      const ids = target?.file.root === JELLYFIN_ROOT ? jellyfinIdsOf(target.file.relPath) : null;
      if (!entry || !target || !ids) return h.response("Invalid or expired link").code(403);
      // Only what a playlist sent from here named for this link.
      const { p, s } = request.query as { p?: unknown; s?: unknown };
      const part = typeof p === "string" ? p : "";
      if (!isPlaylistPart(part, ids) || s !== partSignature(String((request.query as any).t), part)) return h.response("Not found").code(404);
      const jfPath = `/Videos/${ids.itemId}/${part}`;
      if (/\.m3u8(\?|$)/.test(part)) {
        let res: Response;
        try {
          res = await jellyfinFetch(jfPath, { signal: AbortSignal.timeout(60_000) });
        } catch {
          return h.response("Jellyfin is not reachable").code(502);
        }
        const list = res.ok ? rewrittenPlaylist(await res.text(), String((request.query as any).t), ids, part) : null;
        if (list === null) return h.response("Jellyfin could not prepare this file").code(502);
        return h.response(list)
          .type("application/vnd.apple.mpegurl").header("Cache-Control", "no-store");
      }
      streamTracker.touch("vod", clientIp(request), `local:${target.file.id}`, entry.userLabel, { kind: "movie", label: entry.label, category: entry.category });
      return relayJellyfin(request, h, jfPath, { fallbackType: "video/mp2t" });
    },
  },
  {
    // Browser fallback playlist (content/library/remux.ts): keyframe-aligned segments.
    method: "GET",
    path: "/api/local/hls/index.m3u8",
    handler: async (request, h) => {
      const entry = streamTokenFromRequest(request);
      const target = entry ? await fileForToken(entry.resource) : null;
      if (!entry || !target) return h.response("Invalid or expired link").code(403);
      // The first time, the keyframes are read (can take a while on a big file): wait up to
      // 25 s, then ask the player to retry (it does, for a few minutes).
      if (!target.abs) return h.response("This file cannot be prepared for the browser").code(415);
      const kf = await Promise.race([keyframesFor(target.file, target.abs), new Promise<"wait">((r) => setTimeout(() => r("wait"), 25_000))]);
      if (kf === "wait") return h.response("Preparing").code(503).header("Retry-After", "5");
      if (!kf) return h.response("This file cannot be prepared for the browser").code(415);
      const segs = segmentsFor(kf, target.file.duration ?? kf[kf.length - 1] + 6);
      return h.response(playlistFor(segs, String((request.query as any).t))).type("application/vnd.apple.mpegurl").header("Cache-Control", "no-store");
    },
  },
  {
    method: "GET",
    path: "/api/local/hls/seg.ts",
    handler: async (request, h) => {
      const entry = streamTokenFromRequest(request);
      const target = entry ? await fileForToken(entry.resource) : null;
      if (!entry || !target) return h.response("Invalid or expired link").code(403);
      if (!target.abs) return h.response("This file cannot be prepared for the browser").code(415);
      const kf = await keyframesFor(target.file, target.abs);
      const segs = kf ? segmentsFor(kf, target.file.duration ?? kf[kf.length - 1] + 6) : [];
      const seg = segs[Number((request.query as any).i)];
      if (!seg) return h.response("No such segment").code(404);
      streamTracker.touch("vod", clientIp(request), `local:${target.file.id}`, entry.userLabel, { kind: "movie", label: entry.label, category: entry.category });
      const proc = segmentProcess(target.file, target.abs, seg);
      request.raw.req.on("close", () => { if (!proc.killed) proc.kill("SIGKILL"); });
      proc.stderr?.on("data", () => {});
      return h.response(proc.stdout!).type("video/mp2t").header("Cache-Control", "private, max-age=3600");
    },
  },
  {
    // TMDB artwork through our own disk cache (content/imageCache.ts). Public like every
    // image route; only TMDB's own size names and file names are accepted.
    method: "GET",
    path: "/api/images/tmdb/{size}/{file}",
    handler: async (request, h) => {
      const { size, file } = request.params as { size: string; file: string };
      if (!validCacheRequest(size, file)) return h.response("Not found").code(404);
      const bytes = await cachedImage(size, file);
      if (!bytes) return h.redirect(`https://image.tmdb.org/t/p/${size}/${file}`); // TMDB answers itself
      const type = IMAGE_MIME[path.extname(file).toLowerCase()] ?? (file.endsWith(".svg") ? "image/svg+xml" : "application/octet-stream");
      const res = h.response(bytes).type(type).header("Cache-Control", "public, max-age=31536000, immutable");
      if (type === "image/svg+xml") for (const [k, v] of Object.entries(svgHeaders)) res.header(k, v);
      return res;
    },
  },
  {
    // Artwork beside a local title (content/library/art.ts). Public like every image route
    // (an <img> cannot send a token), but signed: only URLs this server handed out work.
    method: "GET",
    path: "/api/images/local",
    handler: async (request, h) => {
      const q = request.query as any;
      const a = String(q.a || "");
      if (!/^(f?\d+|c(movie|series)_[\w-]+)\.(poster|backdrop|logo|still)\.\d+$/.test(a) || !verifyArt(a, q.s)) return h.response("Not found").code(404);
      const [id, kind] = a.split(".");
      const width = Number(q.w);
      const scaleTo = q.w !== undefined && ART_WIDTHS.has(width) ? width : undefined;
      // Jellyfin's artwork, relayed (Jellyfin scales it). The version in the URL changes with the image.
      const jf = id.startsWith("c") ? null : id.startsWith("f")
        ? await MediaFile.findByPk(Number(id.slice(1)), { attributes: ["id", "root", "relPath", "thumb"] }).then((mf) => (mf?.root === JELLYFIN_ROOT && mf.thumb ? jellyfinIdsOf(mf.relPath)?.itemId ?? null : null))
        : await LocalItem.findByPk(Number(id), { attributes: ["id", "root", "relPath", "art"] }).then((it) => (it?.root === JELLYFIN_ROOT && (it.art as any)?.[kind] ? it.relPath : null));
      if (jf) {
        const jfPath = jellyfinImagePath(jf, kind as any, scaleTo);
        if (!jfPath) return h.response("Not found").code(404);
        return relayJellyfin(request, h, jfPath, { cache: "public, max-age=31536000, immutable", fallbackType: "image/jpeg" });
      }
      let file: string | null = null, named = "";
      if (id.startsWith("c")) {
        // Custom artwork chosen in the admin page (content/customArt.ts).
        file = await customArtPath(id.slice(1), kind);
      } else if (id.startsWith("f")) {
        // An episode still beside its video.
        const mf = await MediaFile.findByPk(Number(id.slice(1)), { attributes: ["id", "libraryId", "root", "thumb"] });
        if (mf?.thumb) { named = mf.thumb; file = pathOf(await placeOf(mf, [mf.thumb], `picture ${a}`)); }
      } else {
        const item = await LocalItem.findByPk(Number(id), { attributes: ["id", "libraryId", "root", "relPath", "art"] });
        const name = (item?.art as any)?.[kind];
        if (item && name) { named = String(name); file = pathOf(await placeOf(item, [item.relPath, name], `picture ${a}`)); }
      }
      if (!file) return h.response("Not found").code(404);
      const type = IMAGE_MIME[path.extname(named || file).toLowerCase()];
      if (!type) return h.response("Not found").code(404);
      // `w` (342, 780, 1280): a copy scaled to that width (content/library/artSizes.ts), else
      // the original. Not signed: it only picks a smaller copy of what the signature allows.
      if (scaleTo) {
        const scaled = await scaledArt(file, `${a}.${q.s}`, scaleTo);
        const copy = scaled ? await openFile(scaled) : null;
        if (copy) return h.response(sendFile(request, copy.fd)).type("image/jpeg").header("Cache-Control", "public, max-age=31536000, immutable");
      }
      const open = await openFile(file);
      if (!open) return h.response("Not found").code(404);
      // The version in the URL changes when the file does, so devices may keep it for a year.
      return h.response(sendFile(request, open.fd)).type(type).header("Cache-Control", "public, max-age=31536000, immutable");
    },
  },
  {
    method: "GET", // Hapi answers HEAD for GET routes too
    path: "/api/local/stream",
    handler: async (request, h) => {
      const entry = streamTokenFromRequest(request);
      const target = entry ? await fileForToken(entry.resource) : null;
      if (!entry || !target) {
        // A link that was made here is no guess, also when its file is gone.
        if (!entry && (request.query as any)?.t && !request.app?.streamTokenKnown) recordFromRequest(request, "stream_token_invalid");
        return h.response({ error: "Invalid or expired link" }).code(403);
      }
      if (target.file.root === JELLYFIN_ROOT) {
        const ids = jellyfinIdsOf(target.file.relPath);
        const jfPath = ids ? jellyfinStreamPath(ids.itemId, ids.sourceId) : null;
        if (!jfPath) return h.response({ error: "Invalid or expired link" }).code(403);
        streamTracker.touch("vod", clientIp(request), `local:${target.file.id}`, entry.userLabel, { kind: "movie", label: entry.label, category: entry.category });
        return relayJellyfin(request, h, jfPath, { range: true, fallbackType: MIME["." + (target.file.container || "")] });
      }
      const open = target.abs ? await openFile(target.abs) : null;
      if (!open) return h.response({ error: "The file is not reachable (is the disk online?)" }).code(404);
      const { fd, size } = open;
      const type = MIME[path.extname(target.file.relPath).toLowerCase()] ?? "application/octet-stream";
      streamTracker.touch("vod", clientIp(request), `local:${target.file.id}`, entry.userLabel, {
        kind: "movie", label: entry.label, category: entry.category,
      });

      const range = parseRange(request.headers.range as string | undefined, size);
      if (range === "invalid") {
        fs.close(fd, () => {});
        return h.response().code(416).header("Content-Range", `bytes */${size}`);
      }
      const start = range ? range.start : 0;
      const end = range ? range.end : size - 1;
      const length = end - start + 1;
      const base = h.response()
        .type(type)
        .header("Accept-Ranges", "bytes")
        .header("Content-Length", String(length))
        .header("Cache-Control", "private, no-store")
        .header("Access-Control-Allow-Origin", "*");
      if (range) base.code(206).header("Content-Range", `bytes ${start}-${end}/${size}`);
      if (request.method === "head" || size === 0) {
        fs.close(fd, () => {});
        return size === 0 ? base.code(200) : base;
      }

      const stream = sendFile(request, fd, { start, end, highWaterMark: CHUNK });
      stream.on("error", (e) => logger.warn(`[local] read error on file ${target.file.id}: ${e.message}`));
      const res = h.response(stream)
        .type(type)
        .header("Accept-Ranges", "bytes")
        .header("Content-Length", String(length))
        .header("Cache-Control", "private, no-store")
        .header("Access-Control-Allow-Origin", "*");
      if (range) res.code(206).header("Content-Range", `bytes ${start}-${end}/${size}`);
      return res;
    },
  },
  {
    // A subtitle file beside a local video (sidecar), as WebVTT. `s` is its index in the
    // file's sidecar list; the token names the video.
    method: "GET",
    path: "/api/local/subtitle",
    handler: async (request, h) => {
      const entry = streamTokenFromRequest(request);
      const target = entry ? await fileForToken(entry.resource) : null;
      if (!target) return h.response("Invalid or expired link").code(403);
      const idx = Number((request.query as any)?.s);
      const side = Number.isInteger(idx) ? (target.file.sidecars ?? [])[idx] : undefined;
      if (!side) return h.response("No such subtitle").code(404);
      if (target.file.root === JELLYFIN_ROOT) {
        const ids = jellyfinIdsOf(target.file.relPath);
        const jfPath = ids ? jellyfinSubtitlePath(ids.itemId, ids.sourceId, Number(side.relPath.replace(/^jf:/, ""))) : null;
        if (!jfPath) return h.response("No such subtitle").code(404);
        return relayJellyfin(request, h, jfPath, { fallbackType: "text/vtt" });
      }
      const subPath = pathOf(await placeOf(target.file, [side.relPath], `a subtitle of file ${target.file.id}`));
      if (!subPath) return h.response("Subtitle not readable").code(404);
      if (side.format === "ass" || side.format === "ssa") {
        // Styled subtitles: FFmpeg turns them into plain WebVTT cues.
        const proc = startFfmpeg(["-nostdin", "-v", "error", ...ASS_INPUT, "-i", subPath, "-f", "webvtt", "pipe:1"]);
        request.raw.req.on("close", () => { if (!proc.killed) proc.kill("SIGKILL"); });
        proc.stderr?.on("data", () => {});
        return h.response(proc.stdout).type("text/vtt").header("Access-Control-Allow-Origin", "*");
      }
      try {
        const raw = await fs.promises.readFile(subPath, "utf-8");
        const vtt = toVtt(raw);
        if (!vtt) return h.response("Unsupported subtitle file").code(415);
        return h.response(vtt).type("text/vtt").header("Access-Control-Allow-Origin", "*");
      } catch {
        return h.response("Subtitle not readable").code(404);
      }
    },
  },
];
