import { httpClient } from "@/streaming/httpClient";
import { initialConfig, directLinks } from "@/config/server";
import { serverManager } from "@/serverManager";
import NodeCache from "node-cache";
import { logger } from "@/infra/logger";
import { reasonOf } from "@/infra/logSafe";
import { relayLink, rewriteTag, type LinkKind } from "@/streaming/playlistLinks";
import { mintOrReuseStreamToken } from "@/services/StreamTokens";
import { requestMetrics } from "@/services/RequestMetrics";
import { pruneSegments, segmentKey, primeSegment, readSegment, type CachedSegment } from "@/services/segmentCache";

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
  /** Per playlist of the channel (listOf; "" is the channel's own address): its segments' full
   *  addresses by sequence number. Playlists number their segments independently. */
  lists: Map<string, Map<number, string>>;
  subpath?: string;
  subpathRedirects?: Map<string, string>;
  /** The variant and audio playlists the provider's master listed (the only ones a client may
   *  name, see allowedSubpath), each with the id its segments are kept under. */
  offered: Map<string, string>;
}

/** Enough for a master whose addresses carry a new token on every fetch. */
const MAX_OFFERED = 500;
const MAX_LISTS = 50;

const pathOf = (name: string) => name.split("?")[0];
const fileOf = (name: string) => pathOf(name).split("/").pop() ?? "";
const isVariantLine = (line: string) => /.m3u8/.test(line);

/** The playlists a master lists: its variant lines, then its audio and subtitle ones. */
function variantsIn(master: string): string[] {
  const lines = new Set<string>(), media = new Set<string>();
  for (const raw of master.split("\n")) {
    const line = raw.trim();
    const uri = /^#EXT-X-MEDIA:.*URI="([^"]+)"/.exec(line)?.[1];
    if (uri) media.add(uri.trim());
    else if (line && !line.startsWith("#") && isVariantLine(line)) lines.add(line);
  }
  return [...new Set([...lines, ...media])];
}

/**
 * Remembers a master's playlists. A playlist's id is its path, which stays when its query carries
 * a new token on every fetch; the whole name when only the query tells two of them apart.
 */
function offer(record: CacheRecord, names: string[]): void {
  const paths = names.map(pathOf);
  names.forEach((name, i) => {
    record.offered.delete(name);
    record.offered.set(name, paths.indexOf(paths[i]) === paths.lastIndexOf(paths[i]) ? paths[i] : name);
  });
  while (record.offered.size > MAX_OFFERED) record.offered.delete(record.offered.keys().next().value as string);
}

const listOf = (record: CacheRecord, name: string | undefined): string => (name ? record.offered.get(name) ?? name : "");

/** The one of `names` that `name` stands for: the same path, else the same file name. */
function nearest(names: string[], name: string): string | undefined {
  const file = fileOf(name);
  return names.find((n) => pathOf(n) === pathOf(name)) ?? (file ? names.find((n) => fileOf(n) === file) : undefined);
}

/**
 * The playlist a client's variant stands for: one the provider's master listed. One from an older
 * master (a new token since, a restart) becomes the listed one with the same path or file name,
 * else the channel's first variant.
 */
export function allowedSubpath(
  record: { offered: { has(name: string): boolean; keys(): Iterable<string> }; subpath?: string },
  asked: string | undefined,
): string | undefined {
  const name = asked?.trim();
  if (!name) return record.subpath;
  if (record.offered.has(name)) return name;
  return nearest([...record.offered.keys()].reverse(), name) ?? record.subpath;
}

const isPlaylist = (res: { status: number; data: unknown }): boolean =>
  res.status >= 200 && res.status < 300 && String(res.data).trim().startsWith("#EXTM3U");

/**
 * A playlist of segments that is none, twice. Players ask again after a 5xx, and stop at a playlist that is none, or
 * at a 4xx, which says that their own link is over: the provider's is not about that.
 */
function noneTwice(status: number): { error: string; code: number } {
  const code = status >= 500 && status < 600 ? status : 502;
  if (code !== status) logger.warn(`Error generating playlist: HTTP ${status}, and no playlist`);
  return { error: `Upstream Error ${code}`, code };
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
    // Records are shared, not copied on every read (`useClones`): a request changes one in place.
    this.cache = new NodeCache({ stdTTL: 600, checkperiod: 60, useClones: false });
    this.pendingCommands = new Map();
  }

  // Mints an opaque token mapping to resourceId (segmentCache.ts segmentKey) + identity —
  // the client only ever sees /player/{token}.ts, never the real cmd.
  public generateSignedUrl(resourceId: string, userLabel: string, ip?: string): string {
    const token = mintOrReuseStreamToken(resourceId, userLabel, undefined, undefined, ip);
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

    const record: CacheRecord = { baseUrl, lists: new Map(), offered: new Map() };
    const text = String(res.data);
    offer(record, variantsIn(text));
    // The variant played when none is asked for: the first line that ends in .m3u8.
    record.subpath = text.split("\n").map((l) => l.trim()).find((l) => !l.startsWith("#") && l.endsWith(".m3u8"));
    this.keepSegments(record, "", text, finalUrl);

    this.cache.set(cmd, record);
    return "";
  }

  /**
   * Keeps the segments a media playlist lists under `list`, and gives the playlist's lines to
   * `each` with the sequence number of those that are segments.
   */
  private keepSegments<T>(record: CacheRecord, list: string, text: string, from: string, each?: (line: string, seq: number | null) => T): T[] {
    const seqMatch = text.match(this.sequenceRegex);
    const first = seqMatch ? parseInt(seqMatch[1], 10) : 0;
    const segments = record.lists.get(list) ?? new Map<number, string>();
    let next = first;
    const out: T[] = [];
    for (const line of text.split("\n")) {
      let seq: number | null = null;
      if (line.trim() !== "" && !line.startsWith("#") && !isVariantLine(line)) {
        seq = next++;
        segments.set(seq, new URL(line.trim(), from).href);
      }
      if (each) out.push(each(line, seq));
    }
    if (next === first) return out;
    pruneSegments(segments, first, next - 1);
    record.lists.delete(list);
    record.lists.set(list, segments);
    if (record.lists.size > MAX_LISTS) record.lists.delete(record.lists.keys().next().value as string);
    return out;
  }

  public async getPlaylist(
    cmd: string,
    play: string | undefined,
    subpathQuery: string | undefined,
    userLabel: string,
    ip?: string,
  ): Promise<string | { error: string; code: number }> {
    logger.info(
      `[LiveStreamService] getPlaylist called (play=${play}, variant=${subpathQuery ? "yes" : "no"})`,
    );
    try {
      const isNew = !this.cache.get(cmd);
      if (isNew) {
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

        if (!isPlaylist(res)) {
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
            return noneTwice(refreshedRes.status);
          }

          record.baseUrl = newBaseUrl;

          const fresh = variantsIn(String(refreshedRes.data));
          const newSubpath = nearest(fresh, subpath) ?? fresh.find((name) => name.endsWith(".m3u8"));
          offer(record, fresh);
          record.subpathRedirects ??= new Map();
          if (asked && newSubpath && asked !== newSubpath) record.subpathRedirects.set(asked, newSubpath);

          const subUrl = new URL(newSubpath || subpath, record.baseUrl).href;
          res = await fetchPlaylist(subUrl, true);
          this.cache.set(cmd, record as CacheRecord);
          // The lines of another page would take the place of the real segments.
          if (!isPlaylist(res)) return noneTwice(res.status);
        }

        const from = res.request?.res?.responseUrl || res.config?.url || subUrl;
        const link = (address: string, kind: LinkKind) => relayLink(address, kind, { userLabel, live: true, ip });
        // The name the client was given, not the one it leads to now: its links stay the same.
        const list = listOf(record, asked);
        const modifiedLines = this.keepSegments(record, list, String(res.data), from, (line, seq) => {
          if (seq !== null) return this.generateSignedUrl(segmentKey(cmd, seq, list), userLabel, ip);
          if (line.trim() === "") return line;
          return line.startsWith("#") ? rewriteTag(line, from, link) : link(new URL(line.trim(), from).href, "playlist");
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
        // A known channel that is its own playlist.
        const isOwn = !isNew && record.offered.size === 0;
        let res = await fetchPlaylist(masterUrl, isOwn);
        if (isOwn && !isPlaylist(res)) {
          // As for a variant: a page's lines would take the place of the segments.
          res = await fetchPlaylist(masterUrl, true);
          if (!isPlaylist(res)) return noneTwice(res.status);
          const finalUrl = res.request?.res?.responseUrl || masterUrl;
          record.baseUrl = finalUrl.substring(0, finalUrl.lastIndexOf("/") + 1);
        }

        if (res.status < 200 || res.status >= 300) {
          return { error: `Upstream Error ${res.status}`, code: res.status };
        }

        const from = res.request?.res?.responseUrl || res.config?.url || masterUrl;
        const link = (address: string, kind: LinkKind) => relayLink(address, kind, { userLabel, live: true, ip });
        offer(record, variantsIn(String(res.data)));
        // The link to one of the master's playlists. Its name stays in the token: it can hold
        // the provider's host or the account, or be one the server's own request check refuses.
        const variantLink = (name: string) =>
          `/live.m3u8?t=${mintOrReuseStreamToken(cmd, userLabel, undefined, { variant: name.trim() }, ip)}&play=1`;
        const modifiedLines = this.keepSegments(record, "", String(res.data), from, (line, seq) => {
          if (seq !== null) return this.generateSignedUrl(segmentKey(cmd, seq), userLabel, ip);
          if (line.trim() === "") return line;
          if (line.startsWith("#EXT-X-MEDIA:")) return line.replace(/URI="([^"]+)"/, (_match, uri) => `URI="${variantLink(uri)}"`);
          return line.startsWith("#") ? rewriteTag(line, from, link) : variantLink(line);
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

  /**
   * The address of a segment, and the list it is in. A resource id without a list is the channel's
   * own playlist, or its first variant (links from before the list was part of the id).
   */
  private segmentOf(cmd: string, seq: number, list: string | undefined): { address: string; list: string } | undefined {
    const record = this.cache.get<CacheRecord>(cmd);
    if (!record) return undefined;
    const lists = list === undefined ? ["", listOf(record, record.subpath)] : [list];
    if (list !== undefined) {
      // The same playlist under another id: a newer master made its path ambiguous, or unique.
      const name = allowedSubpath(record, list);
      if (name && pathOf(name) === pathOf(list)) lists.push(listOf(record, name));
    }
    for (const id of lists) {
      const address = record.lists.get(id)?.get(seq);
      if (address) return { address, list: id };
    }
    return undefined;
  }

  // Called by /player/{token} once the token layer has already resolved and
  // authorized resourceId (segmentCache.ts segmentKey) + identity — no separate
  // signature to check here.
  public async getSegmentByResourceId(
    resourceId: string,
    headers: any,
    userLabel: string,
    ip?: string,
  ): Promise<any> {
    const [cmd, seqStr, ...rest] = resourceId.split("<_>");
    const seqId = Number(seqStr);
    const list = rest.length ? rest.join("<_>") : undefined;

    let segment = this.segmentOf(cmd, seqId, list);
    if (!segment) {
      if (!this.cache.get(cmd)) await this.populateCache(cmd);
      const name = list ?? this.cache.get<CacheRecord>(cmd)?.subpath;
      logger.info(
        `[LiveStreamService] Segment ${seqId} missing in cache. Refreshing the playlist...`,
      );
      await this.getPlaylist(cmd, name ? "1" : undefined, name, userLabel, ip);
      segment = this.segmentOf(cmd, seqId, list);
      if (!segment) throw new Error("Segment not found");
    }
    const segmentUrl = segment.address;

    // Shared cache — same reasoning as the Stalker path in src/routes/live.ts:
    // `cmd` is identical for every viewer of this channel (populateCache keys
    // purely on `cmd`, never anything per-user), so a segment fetched for one
    // viewer is reusable by the next instead of everyone independently
    // re-fetching identical bytes from the portal. Range requests skip this —
    // the cache only ever holds a full segment buffer, not partial ranges.
    if (!headers?.range) {
      const key = segmentKey(cmd, seqId, segment.list);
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
