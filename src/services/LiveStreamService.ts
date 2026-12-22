import { httpClient } from "@/streaming/httpClient";
import { initialConfig, directLinks } from "@/config/server";
import { serverManager } from "@/serverManager";
import NodeCache from "node-cache";
import { AxiosResponse } from "axios";
import { logger } from "@/infra/logger";
import { reasonOf } from "@/infra/logSafe";
import { relayLink, rewriteTag, type LinkKind } from "@/streaming/playlistLinks";
import { mintOrReuseStreamToken } from "@/services/StreamTokens";
import { requestMetrics } from "@/services/RequestMetrics";
import { segmentKey, primeSegment, readSegment, type CachedSegment } from "@/services/segmentCache";

// Live playlist/segment fetches go straight to the portal's media URLs via httpClient,
// bypassing the provider's makeRequest() (which only handles the portal's JSON API and
// is already instrumented separately) — track these here so "requests to the portal"
// covers the actual media traffic too, not just channel-link resolution calls.
async function trackedGet(url: string, config: Record<string, any>) {
  try {
    const res = await httpClient.get(url, config);
    requestMetrics.record("live", "success", res.status);
    return res;
  } catch (err: any) {
    requestMetrics.record("live", "error", err?.response?.status);
    throw err;
  }
}

interface CacheRecord {
  baseUrl: string;
  segments: Map<number, string>;
  subpath?: string;
  subpathRedirects?: Map<string, string>;
  variantBaseUrl?: string;
  /** The variant and audio playlists the provider's master listed: the only ones a client's
   *  `subpath` may name (see allowedSubpath). */
  offered: Set<string>;
}

/** Enough for a master whose addresses carry a new token on every fetch. */
const MAX_OFFERED = 500;

function offer(record: CacheRecord, subpath: string): void {
  record.offered.delete(subpath);
  record.offered.add(subpath);
  if (record.offered.size > MAX_OFFERED) record.offered.delete(record.offered.values().next().value as string);
}

const fileOf = (subpath: string) => subpath.split("?")[0].split("/").pop() ?? "";

/**
 * The playlist a client's `subpath` stands for: one the provider's master listed. One from
 * an older master (a new token since, a restart) becomes the listed one with the same file name,
 * else the channel's first variant.
 */
export function allowedSubpath(record: Pick<CacheRecord, "offered" | "subpath">, asked: string | undefined): string | undefined {
  if (!asked) return record.subpath;
  if (record.offered.has(asked)) return asked;
  const file = fileOf(asked);
  if (file) for (const o of [...record.offered].reverse()) if (fileOf(o) === file) return o;
  return record.subpath;
}

/** The headers a segment request takes to the provider. */
function upstreamHeaders(headers: any): Record<string, string> {
  const out: Record<string, string> = {};
  for (const name of ["user-agent", "accept", "range"]) if (typeof headers?.[name] === "string") out[name] = headers[name];
  return out;
}

export class LiveStreamService {
  private cache: NodeCache;
  private pendingCommands: Map<string, Promise<string | null>>;
  private sequenceRegex = /#EXT-X-MEDIA-SEQUENCE:(\d+)/;

  constructor() {
    this.cache = new NodeCache({ stdTTL: 600, checkperiod: 60 });
    this.pendingCommands = new Map();
  }

  // Mints an opaque token mapping to resourceId ("cmd<_>seq") + identity —
  // the client only ever sees /player/{token}.ts, never the real cmd.
  public generateSignedUrl(resourceId: string, userLabel: string): string {
    const token = mintOrReuseStreamToken(resourceId, userLabel);
    return `/player/${token}.ts`;
  }

  private async populateCache(cmd: string): Promise<string> {
    if (this.pendingCommands.has(cmd)) {
      const result = await this.pendingCommands.get(cmd)!;
      if (result === null) {
        throw new Error("Stream Not Found");
      }
      return result;
    }

    const promise = serverManager
      .getProvider()
      .getChannelLink(cmd)
      .then((res) => res.js.cmd);
    this.pendingCommands.set(cmd, promise);

    const masterUrl = await promise.finally(() => {
      this.pendingCommands.delete(cmd);
    });

    if (!masterUrl) {
      throw new Error("Stream Not Found");
    }

    const headers = directLinks()
      ? { "User-Agent": "VLC/3.0.16 LibVLC/3.0.16" }
      : {};

    const res = await trackedGet(masterUrl, { headers });

    if (res.status >= 400) {
      throw new Error(`Upstream Error ${res.status}`);
    }

    const finalUrl = res.request?.res?.responseUrl || masterUrl;
    const baseUrl = finalUrl.substring(0, finalUrl.lastIndexOf("/") + 1);

    const seqMatch = res.data.match(this.sequenceRegex);
    let currentSeq = seqMatch ? parseInt(seqMatch[1], 10) : 0;

    const lines = res.data.split("\n");
    const segments = new Map<number, string>();
    let subpath: string | undefined;
    const offered = new Set<string>();

    // Only baseUrl/segments/subpath are actually consumed by callers (they
    // re-read this.cache after awaiting populateCache) — the modified line
    // text itself is never used, so just populate segments/subpath here.
    lines.forEach((line: string) => {
      const media = /^#EXT-X-MEDIA:.*URI="([^"]+)"/.exec(line);
      if (media) offered.add(media[1]);
      if (line.startsWith("#") || line.trim() === "") return;
      if (line.match(".m3u8")) offered.add(line);
      if (line.endsWith(".m3u8")) {
        if (!subpath) subpath = line.trim();
        return;
      }
      segments.set(currentSeq, line);
      currentSeq++;
    });

    this.cache.set(cmd, { baseUrl, segments, subpath, offered } as CacheRecord);
    return "";
  }

  public async getPlaylist(
    cmd: string,
    play: string | undefined,
    subpathQuery: string | undefined,
    userLabel: string,
  ): Promise<string | { error: string; code: number }> {
    logger.info(
      `[LiveStreamService] getPlaylist called (play=${play}, variant=${subpathQuery ? "yes" : "no"})`,
    );
    try {
      if (!this.cache.get(cmd)) {
        await this.populateCache(cmd);
      }
      const record: CacheRecord | undefined = this.cache.get(cmd);
      if (!record) {
        return { error: "Stream Not Found", code: 404 };
      }

      const fetchPlaylist = async (url: string, isSubpath: boolean = false) => {
        const headers = directLinks()
          ? { "User-Agent": "VLC/3.0.16 LibVLC/3.0.16" }
          : {};
        const res = await trackedGet(url, { headers });

        if (!isSubpath && [301, 302, 403].includes(res.status)) {
          const newMasterUrl = await serverManager
            .getProvider()
            .getChannelLink(cmd)
            .then((res) => res.js.cmd);

          if (newMasterUrl) {
            const refreshedRes = await trackedGet(newMasterUrl, { headers });

            const finalUrl =
              refreshedRes.request?.res?.responseUrl || newMasterUrl;
            const newBaseUrl = finalUrl.substring(
              0,
              finalUrl.lastIndexOf("/") + 1,
            );

            if (record) {
              record.baseUrl = newBaseUrl;
              this.cache.set(cmd, record as CacheRecord);
            }
            return refreshedRes;
          }
        }
        return res;
      };

      let subpath = allowedSubpath(record, subpathQuery);
      const asked = subpath;

      if (
        subpath &&
        record.subpathRedirects &&
        record.subpathRedirects.has(subpath)
      ) {
        subpath = record.subpathRedirects.get(subpath);
      }

      if (play === "1" && subpath) {
        logger.info(
          `[LiveStreamService] Fetching a media playlist`,
        );
        const subUrl = new URL(subpath, record.baseUrl).href;
        let res = await fetchPlaylist(subUrl, true);

        if (res.status < 200 || res.status >= 300 || !res.data) {
          logger.warn(
            `[LiveStreamService] Subpath fetch failed (status ${res.status}). Refreshing master URL...`,
          );

          const newMasterUrl = await serverManager
            .getProvider()
            .getChannelLink(cmd)
            .then((res) => res.js.cmd);
          if (!newMasterUrl) return { error: "Stream Not Found", code: 404 };

          const headers = directLinks()
            ? { "User-Agent": "VLC/3.0.16 LibVLC/3.0.16" }
            : {};
          const refreshedRes = await trackedGet(newMasterUrl, { headers });

          const finalUrl =
            refreshedRes.request?.res?.responseUrl || newMasterUrl;
          const newBaseUrl = finalUrl.substring(
            0,
            finalUrl.lastIndexOf("/") + 1,
          );

          if (
            refreshedRes.status < 200 ||
            refreshedRes.status >= 300 ||
            !refreshedRes.data
          ) {
            return {
              error: `Upstream Error ${refreshedRes.status}`,
              code: refreshedRes.status,
            };
          }

          record.baseUrl = newBaseUrl;

          const lines = refreshedRes.data.split("\n");
          let newSubpath = "";

          const oldFilename = subpath.split("?")[0].split("/").pop();

          for (const line of lines) {
            if (line.trim().endsWith(".m3u8")) {
              if (!newSubpath) newSubpath = line.trim();
              if (oldFilename && line.includes(oldFilename)) {
                newSubpath = line.trim();
                break;
              }
            }
          }

          if (!record.subpathRedirects) {
            record.subpathRedirects = new Map();
          }
          if (newSubpath) offer(record, newSubpath);
          if (asked && newSubpath && asked !== newSubpath) record.subpathRedirects.set(asked, newSubpath);

          const subUrl = new URL(newSubpath || subpath, record.baseUrl).href;
          res = await fetchPlaylist(subUrl, true);
          this.cache.set(cmd, record as CacheRecord);
        }

        const finalVariantUrl =
          res.request?.res?.responseUrl || res.config?.url;
        if (finalVariantUrl) {
          record.variantBaseUrl = finalVariantUrl.substring(
            0,
            finalVariantUrl.lastIndexOf("/") + 1,
          );
        }

        const seqMatch = (res as AxiosResponse).data.match(this.sequenceRegex);
        let currentSeq = seqMatch ? parseInt(seqMatch[1], 10) : 0;

        const link = (address: string, kind: LinkKind) => relayLink(address, kind, { userLabel, live: true });
        const from = finalVariantUrl || subUrl;
        const lines = (res as AxiosResponse).data.split("\n");
        const modifiedLines = lines.map((line: string) => {
          if (line.trim() === "") return line;
          if (line.startsWith("#")) return rewriteTag(line, from, link);
          if (line.match(".m3u8")) return link(new URL(line.trim(), from).href, "playlist");

          const resourceId = `${cmd}<_>${currentSeq}`;
          record.segments.set(currentSeq, line);
          currentSeq++;

          return this.generateSignedUrl(resourceId, userLabel);
        });

        this.cache.set(cmd, record as CacheRecord);
        const output = modifiedLines.join("\n");
        logger.info(
          `[LiveStreamService] Generated a media playlist of ${modifiedLines.length} lines`,
        );

        if (output.includes("#EXT-X-STREAM-INF")) {
          logger.warn(
            "[LiveStreamService] WARNING: Returned content looks like a Master Playlist but play=1 was requested!",
          );
        }

        return output;
      } else {
        logger.info(
          `[LiveStreamService] Returning a master playlist (play=${play})`,
        );
        const masterUrl = await serverManager
          .getProvider()
          .getChannelLink(cmd)
          .then((res) => res.js.cmd);
        const res = await fetchPlaylist(masterUrl);

        if (res.status < 200 || res.status >= 300) {
          return { error: `Upstream Error ${res.status}`, code: res.status };
        }

        const seqMatch = (res as AxiosResponse).data.match(this.sequenceRegex);
        let currentSeq = seqMatch ? parseInt(seqMatch[1], 10) : 0;

        const link = (address: string, kind: LinkKind) => relayLink(address, kind, { userLabel, live: true });
        const from = res.request?.res?.responseUrl || res.config?.url || masterUrl;
        // The link to one of the master's playlists. Its name stays in the token: it can hold
        // the provider's host or the account, or be one the server's own request check refuses.
        const variantLink = (uri: string) => {
          offer(record, uri);
          return `/live.m3u8?t=${mintOrReuseStreamToken(cmd, userLabel, undefined, { variant: uri })}&play=1`;
        };
        const lines = (res as AxiosResponse).data.split("\n");
        const modifiedLines = lines.map((line: string) => {
          if (line.trim() === "") return line;

          if (line.startsWith("#EXT-X-MEDIA:")) {
            return line.replace(/URI="([^"]+)"/, (_match, uri) => `URI="${variantLink(uri)}"`);
          }

          if (line.startsWith("#")) return rewriteTag(line, from, link);

          if (line.match(".m3u8")) return variantLink(line);

          const resourceId = `${cmd}<_>${currentSeq}`;
          record.segments.set(currentSeq, line);
          currentSeq++;

          return this.generateSignedUrl(resourceId, userLabel);
        });

        this.cache.set(cmd, record as CacheRecord);
        return modifiedLines.join("\n");
      }
    } catch (error: any) {
      const message = error instanceof Error ? error.message : String(error);
      logger.error(`Error generating playlist: ${reasonOf(error)}`);
      if (message.includes("Upstream Error")) {
        const code = parseInt(message.split(" ").pop() || "500");
        return { error: message, code: isNaN(code) ? 500 : code };
      }
      return { error: "Failed to generate URL", code: 500 };
    }
  }

  // Called by /player/{token} once the token layer has already resolved and
  // authorized resourceId ("cmd<_>seq") + identity — no separate signature to
  // check here.
  public async getSegmentByResourceId(
    resourceId: string,
    headers: any,
    userLabel: string,
  ): Promise<any> {
    const [cmd, seqStr] = resourceId.split("<_>");
    const seqId = Number(seqStr);

    let record: CacheRecord | undefined = this.cache.get(cmd);

    if (!record || !record.segments.has(seqId)) {
      if (!record) {
        await this.populateCache(cmd);
        record = this.cache.get(cmd);
      }
      const subpath = record?.subpath;
      logger.info(
        `[LiveStreamService] Segment ${seqId} missing in cache. Refreshing the playlist...`,
      );
      await this.getPlaylist(cmd, subpath ? "1" : undefined, subpath, userLabel);
      record = this.cache.get(cmd);
      if (!record || !record.segments.has(seqId)) {
        throw new Error("Segment not found");
      }
    }

    const segmentPath = record.segments.get(seqId);
    if (!segmentPath) throw new Error("Segment path invalid");

    const baseUrl = record.variantBaseUrl || record.baseUrl;
    const segmentUrl = new URL(segmentPath, baseUrl).href;

    // Shared cache — same reasoning as the Stalker path in src/routes/live.ts:
    // `cmd` is identical for every viewer of this channel (populateCache keys
    // purely on `cmd`, never anything per-user), so a segment fetched for one
    // viewer is reusable by the next instead of everyone independently
    // re-fetching identical bytes from the portal. Range requests skip this —
    // the cache only ever holds a full segment buffer, not partial ranges.
    if (!headers?.range) {
      const key = segmentKey(cmd, seqId);
      primeSegment(key, () => this.fetchSegmentBuffer(segmentUrl, headers));
      const seg = await readSegment(key);
      if (seg) {
        return {
          data: seg.data,
          status: 200,
          headers: { "content-type": seg.contentType, "content-length": String(seg.data.length) },
        };
      }
      // Buffered fetch failed — fall through to the streaming fetch below.
    }

    return await trackedGet(segmentUrl, {
      responseType: "stream",
      headers: upstreamHeaders(headers),
      skipRetry: true,
    } as any);
  }

  private async fetchSegmentBuffer(url: string, headers: any): Promise<CachedSegment | undefined> {
    const res = await trackedGet(url, {
      responseType: "arraybuffer",
      headers: upstreamHeaders(headers),
      skipRetry: true,
    } as any);
    return {
      data: Buffer.from(res.data as any),
      contentType: String(res.headers["content-type"] || "video/mp2t"),
    };
  }
}

export const liveStreamService = new LiveStreamService();
