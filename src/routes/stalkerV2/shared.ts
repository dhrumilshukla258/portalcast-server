import { Op } from "sequelize";
import { ContentMeta } from "@/models/ContentMeta";
import { withArtUrls } from "@/content/library/art";
import { logger } from "@/infra/logger";
import { isProviderHost, relayAgents } from "@/infra/upstreamGuard";
import { isUnservable } from "@/infra/imageFetch";
import { groupDataFor, ratingFields } from "@/content/titleRatings";
import { sealCmd } from "@/infra/sealedCmd";
import { normalizeTitleKey, stripReleaseNoise } from "@/content/titleClean";
import { searchCatalog } from "@/content/searchIndex";
import axios from "axios";
import { Readable } from "stream";
import crypto from "crypto";
import { initialConfig, isPortal } from "@/config/server";
import { ConfigProfile } from "@/models/ConfigProfile";
import { authCheck } from "@/auth/jwt";
import { mintStreamToken } from "@/services/StreamTokens";
import { xtreamCache } from "@/services/xtreamCache";
import { fetchMovieMeta, fetchTVMeta } from "@/content/tmdb";
import { channelLogoPath, proxiedImageUrl } from "@/providers/portalAssets";

// Resolves a stable, human-readable identity label for the "active streams"
// admin view from the request's JWT — undefined for unauthenticated requests
// (stream URLs then carry no uid and show up by IP only).
export const streamUserLabel = (request: any): string | undefined => {
  const payload = authCheck(request);
  return payload ? (payload.email || `user:${payload.userId}`) : undefined;
};

export const CACHE_DURATION_MS = 4 * 60 * 60 * 1000; // 4 hours

// Case-insensitive substring filter over an item list's display name, used
// to search already-warmed DB cache entries instead of issuing a live portal
// search. Lowercases the search term once up front rather than per item.
/**
 * Ranked, typo-tolerant, word-order-independent title search (see content/searchIndex.ts).
 * `indexKey` names the catalog snapshot (e.g. "movie:*") so its index is reused across requests.
 */
export const filterBySearch = <T extends { name?: string }>(items: T[], search: string, indexKey = "default"): T[] => {
  if (!search || !search.trim()) return items;
  return searchCatalog(indexKey, items as any[], search) as T[];
};

export const resolveStalkerUrl = (stalker: any, urlPath: string): string => {
  if (!urlPath) return "";

  let cleanedPath = urlPath.trim();
  const httpMatch = cleanedPath.match(/(https?:\/\/[^\s"']+)/);
  if (httpMatch) {
    cleanedPath = httpMatch[1];
  } else {
    const spaceIndex = cleanedPath.indexOf(" ");
    if (spaceIndex !== -1) {
      const parts = cleanedPath.split(/\s+/);
      const pathPart = parts.find(p => p.startsWith("/") || p.includes("."));
      if (pathPart) {
        cleanedPath = pathPart;
      }
    }
  }

  if (cleanedPath.startsWith("http://") || cleanedPath.startsWith("https://")) {
    return cleanedPath;
  }

  const baseHost = `http://${initialConfig.hostname}:${initialConfig.port}`;
  const context = initialConfig.contextPath ? `/${initialConfig.contextPath}` : "";
  const normalizedPath = cleanedPath.startsWith("/") ? cleanedPath : `/${cleanedPath}`;

  if (context && normalizedPath.startsWith(context)) {
    return `${baseHost}${normalizedPath}`;
  }
  return `${stalker.getBaseUrl()}${normalizedPath}`;
};

/** What a device says to any host; the rest (MAC, serial number, token) is for the portal's own (rust/crates/provider/src/provider_downloads.rs). */
const isForAll = (name: string) => /^(accept|user-agent)$/i.test(name);

/** The axios options for a file of the portal's: its session goes to the portal's host only, also after a redirect, and not
 *  on from https to http. */
export function fileRequest(url: string, headers: Record<string, any>, params: Record<string, any> = {}) {
  const isOwn = isProviderHost(new URL(url).hostname);
  let isHttps = /^https:/i.test(url);
  return {
    headers: isOwn ? headers : Object.fromEntries(Object.entries(headers).filter(([name]) => isForAll(name))),
    params: isOwn ? params : {},
    beforeRedirect: (next: Record<string, any>) => {
      // By `href`: with an outbound proxy axios has put the proxy into `hostname` and `protocol`, and what the proxy needs into two headers.
      const to = new URL(next.href);
      const isOpen = isHttps && to.protocol !== "https:";
      isHttps = to.protocol === "https:";
      if (!isOpen && isProviderHost(to.hostname)) return;
      for (const name of Object.keys(next.headers)) if (!isForAll(name) && !/^(host|proxy-authorization)$/i.test(name)) delete next.headers[name];
    },
  };
}

/** As provider_downloads.rs: playlists that lead to another one, the size of each, and of all addresses together. */
const PLAYLISTS = 5;
const PLAYLIST_BYTES = 8 * 1024 * 1024;
const SEGMENTS_BYTES = 32 * 1024 * 1024;

// Resolves an HLS playlist to its ordered list of absolute media-segment URLs,
// following master->variant redirection if the playlist has no segments of its own.
export const resolveHlsSegmentUrls = async (
  playlistUrl: string,
  headers: Record<string, any>,
  params: Record<string, any>,
  left = PLAYLISTS,
): Promise<string[]> => {
  let isRedirected = false;
  const file = fileRequest(playlistUrl, headers, params);
  const res = await axios({
    ...relayAgents,
    method: "get",
    url: playlistUrl,
    ...file,
    responseType: "text",
    maxContentLength: PLAYLIST_BYTES,
    beforeRedirect: (next) => { isRedirected = true; file.beforeRedirect(next); },
    validateStatus: () => true,
  });
  if (res.status !== 200 && res.status !== 206) {
    throw Object.assign(new Error(`HLS playlist fetch failed (${res.status})`), { status: res.status });
  }
  const text = typeof res.data === "string" ? res.data : String(res.data);
  const lines = text.split("\n").map((l) => l.trim()).filter((l) => l.length > 0);

  // Many CDNs gate every segment (not just the master playlist) behind the same
  // ?token=...&filter=... query string, which relative segment URIs don't carry on their
  // own — so it has to be forwarded onto each resolved segment/variant URL of the same host.
  // Entries are beside where the list came from: after a redirect, not where it was asked for.
  const from: string = (isRedirected && res.request?.res?.responseUrl) || playlistUrl;
  const queryIndex = from.indexOf("?");
  const baseNoQuery = queryIndex === -1 ? from : from.slice(0, queryIndex);
  const playlistQuery = queryIndex === -1 ? "" : from.slice(queryIndex + 1);
  const baseUrl = baseNoQuery.substring(0, baseNoQuery.lastIndexOf("/") + 1);

  const hostOf = (url: string) => { try { return new URL(url).hostname; } catch { return null; } };
  const host = hostOf(from);
  const resolveUri = (uri: string): string => {
    const isWhole = uri.startsWith("http");
    const absolute = isWhole ? uri : `${baseUrl}${uri}`;
    if (!playlistQuery || absolute.includes("?") || (isWhole && hostOf(uri) !== host)) return absolute;
    return `${absolute}?${playlistQuery}`;
  };

  const variantLine = lines.find((l) => !l.startsWith("#") && l.includes(".m3u8"));
  if (variantLine) {
    if (left === 0) throw new Error("HLS playlists without end");
    return resolveHlsSegmentUrls(resolveUri(variantLine), headers, params, left - 1);
  }

  const segmentLines = lines.filter((l) => !l.startsWith("#"));
  if (segmentLines.length === 0) {
    throw new Error("HLS playlist contained no segments");
  }
  let size = 0;
  return segmentLines.map((line) => {
    const segment = resolveUri(line);
    size += segment.length;
    if (size > SEGMENTS_BYTES) throw new Error("HLS playlist too long");
    return segment;
  });
};

// Lazily fetches and yields each segment in order, one at a time — the server never
// holds more than one segment in memory, and the client reassembles the file as it downloads.
export async function* streamHlsSegments(
  segmentUrls: string[],
  headers: Record<string, any>,
  params: Record<string, any>,
): AsyncGenerator<Buffer> {
  for (const segUrl of segmentUrls) {
    const segRes = await axios({
      ...relayAgents,
      method: "get",
      url: segUrl,
      ...fileRequest(segUrl, headers, params),
      responseType: "stream",
      validateStatus: () => true,
    });
    if (segRes.status !== 200 && segRes.status !== 206) {
      throw Object.assign(new Error(`HLS segment fetch failed (${segRes.status})`), { status: segRes.status });
    }
    for await (const chunk of segRes.data as Readable) {
      yield chunk;
    }
  }
}

// Enriches web UI items with TMDB data alongside whatever the portal already provides.
// Images (poster/backdrop) prefer TMDB first, then the portal's own image, then empty —
// TMDB artwork is simply higher quality/more consistent than most portals'. Text details
// (cast/director/overview) go the other way: prefer the portal's own data, and only fall
// back to TMDB when the portal doesn't have it. Results are cached per item (including
// "not found") so this is only a one-time cost per catalog item, not per page load.
//
// Cache misses are NOT awaited — the response returns immediately with whatever's already
// known, and the TMDB lookup runs in the background to populate the cache for next time.
// This keeps every page load fast regardless of TMDB's response time; the trade-off is a
// brand-new (never-viewed) item may show without its TMDB image until a later reload.
/**
 * Fields that would reveal the upstream portal to a client inspecting responses:
 * `stream_icon`/`cover` (raw logo URLs on the portal host) and `direct_source` (a raw
 * stream URL on some portals). Clients only ever use the proxied `screenshot_uri`.
 */
export function stripUpstreamFields(item: any, origin?: string): any {
  if (!item || typeof item !== "object") return item;
  const { stream_icon: _si, direct_source: _ds, cover, ...rest } = item;
  if (typeof cover === "string" && cover) rest.cover = proxiedImageUrl(cover, origin);
  // An upstream stream link (a portal's create_link answer, its CDN URL) is sealed: the
  // client can hand it back for playback but never read or play it (infra/sealedCmd.ts).
  if (rest.cmd !== undefined) rest.cmd = sealCmd(rest.cmd, origin);
  return rest;
}

/**
 * `ownerId`: whose stored details the items get. Omitted: each item's own (catalog lists). A
 * title's id: all of them get that title's (a movie's files: on Stalker a file has its own id,
 * and keying by it gave the file another title's rating, IMDb id and art, owner 2026-10-25:
 * The Matrix showing a 4.8 film's IMDb). null: none (an episode's files have no row of their own).
 */
export async function enrichArtworkFromTmdb(items: any[], kind: "movie" | "series", origin?: string, ownerId?: string | number | null): Promise<any[]> {
  const enriched = await enrichArtworkFromTmdbRaw(items, kind, origin, ownerId);
  const withGroup = await withGroupData(enriched, kind, ownerId);
  return withGroup.map((it) => withTitleKey(stripUpstreamFields(it, origin)));
}

/** content_meta id of a catalog item ("movie_<stream_id>", "series_<series_id>"). */
function contentIdOf(item: any, kind: "movie" | "series"): string | null {
  const raw = kind === "movie" ? item?.stream_id ?? item?.id : item?.series_id ?? item?.id;
  return raw != null && raw !== "" ? `${kind}_${raw}` : null;
}

/**
 * The same rating and details Discover shows, from the title's whole group (every version:
 * "ABC HD", "ABC - Hindi", "ABC Dub"), on Movies / Series list items. The portal's own text
 * stays when it has some; empty description / cast / director are filled. A lookup failure
 * leaves the items as they were.
 */
/** The content id whose stored details an item gets (enrichArtworkFromTmdb's `ownerId`). */
function ownerContentId(item: any, kind: "movie" | "series", ownerId: string | number | null | undefined): string | null {
  if (ownerId === null) return null;
  if (ownerId !== undefined && String(ownerId) !== "" && String(ownerId) !== "0") return `${kind}_${ownerId}`;
  return contentIdOf(item, kind);
}

async function withGroupData(items: any[], kind: "movie" | "series", ownerId?: string | number | null): Promise<any[]> {
  if (ownerId === null) return items;
  let data: Map<string, Record<string, any>>;
  try {
    data = await groupDataFor(items.map((it) => ownerContentId(it, kind, ownerId)).filter((x): x is string => !!x));
  } catch (e: any) {
    logger.warn(`[catalog] group data lookup failed: ${e?.message ?? e}`);
    return items;
  }
  if (data.size === 0) return items;
  const blank = (v: any) => v == null || v === "" || v === "-" || v === "No description available";
  return items.map((it) => {
    const id = ownerContentId(it, kind, ownerId);
    const g = id ? data.get(id) : undefined;
    if (!g) return it;
    return {
      ...it,
      ...ratingFields(g),
      description: blank(it.description) ? g.overview || it.description : it.description,
      actors: blank(it.actors) ? g.cast || it.actors : it.actors,
      director: blank(it.director) ? g.director || it.director : it.director,
    };
  });
}

/**
 * `title_key` (the server's grouping key) and `clean_name` (name without channel prefix
 * or language/quality tags) on every catalog item, so clients group a title's versions
 * the same way Discover does (Search: "ABC Hindi" + "ABC Tamil 4K" = one result) without
 * keeping their own copy of titleClean.ts, which drifted (the TV's still cut "Star Wars"
 * to "Wars"). Clients keep showing the portal's own name everywhere else.
 */
export function withTitleKey(item: any): any {
  if (!item || typeof item !== "object") return item;
  const name = String(item.name || item.title || "");
  if (!name) return item;
  // A year glued to the name that is the title's own year ("Kim's Convenience 2016", year
  // 2016) is not part of the name; titles ending in another year ("Blade Runner 2049") keep it.
  const cleaned = stripReleaseNoise(name) || name;
  const year = String(item.year || item.releaseDate || "").slice(0, 4);
  const noYear = /^\d{4}$/.test(year) ? cleaned.replace(new RegExp(`[\\s_\\-]*[(\\[]?${year}[)\\]]?\\s*$`), "").trim() : cleaned;
  return { ...item, title_key: normalizeTitleKey(name), clean_name: noYear || cleaned };
}

async function enrichArtworkFromTmdbRaw(items: any[], kind: "movie" | "series", origin?: string, ownerId?: string | number | null): Promise<any[]> {
  // Local-library titles carry their own art (folder images, else their matched TMDB art).
  const local = items.filter((it) => it?.is_local);
  if (local.length === items.length) return items.map((it) => withArtUrls(it, origin));
  // The title's stored details (content_meta, filled by enrichment): one indexed read for
  // the page. This replaced a separate TMDB search per catalog item (tmdb_web_* cache),
  // which could even pick different artwork than Discover for the same title.
  const prefix = kind === "movie" ? "movie_" : "series_";
  const ids = items.map((item: any) => {
    if (ownerId === null) return undefined;
    if (ownerId !== undefined && String(ownerId) !== "" && String(ownerId) !== "0") return `${prefix}${ownerId}`;
    const itemId = item.id ?? item.stream_id ?? item.series_id;
    return itemId ? `${prefix}${itemId}` : undefined;
  });
  const wanted = ids.filter((k): k is string => !!k);
  const rows = wanted.length
    ? ((await ContentMeta.findAll({
        where: { id: { [Op.in]: wanted } },
        attributes: ["id", "poster", "backdrop", "backdropHd", "overview", "cast", "director", "trailerKey", "tmdbId"],
        raw: true,
      })) as any[])
    : [];
  const metaById = new Map(rows.map((r) => [r.id as string, r]));

  return Promise.all(
    items.map(async (item: any, idx: number) => {
      if (item?.is_local) return withArtUrls(item, origin); // mixed lists (search)
      const itemId = item.id ?? item.stream_id ?? item.series_id;
      if (!itemId) return item;

      // mapSeriesItem also sets `backdrop_path` to an Xtream-protocol array ([] or
      // [url]) on the same cached object — an empty array is truthy in JS, so a plain
      // `||` would let it silently win over a real TMDB backdrop string. Only accept it
      // here if it's actually a non-empty string.
      const existingBackdrop = typeof item.backdrop_path === "string" && item.backdrop_path
        ? item.backdrop_path
        : undefined;

      const meta = metaById.get(ids[idx]!);

      // Not enriched yet (new in the portal) or not on TMDB: the portal's own art. Enrichment
      // matches new titles in the background; the next page load shows TMDB's.
      if (!meta || !meta.tmdbId) {
        // item.screenshot_uri here is whatever the portal returned raw — proxy
        // it so the upstream host is never sent to the browser (see
        // proxiedImageUrl in portalAssets.ts). Every return path in this
        // function goes through this same rewrite for the same reason.
        // origin makes it absolute — see proxiedImageUrl's comment on why a
        // relative /api/images-shaped path here would get double-prefixed by
        // the frontend's own /api/images convention.
        return { ...item, screenshot_uri: proxiedImageUrl(item.screenshot_uri, origin), backdrop_path: existingBackdrop };
      }

      return {
        ...item,
        screenshot_uri: proxiedImageUrl(meta.poster || item.screenshot_uri, origin),
        backdrop_path: meta.backdrop ? proxiedImageUrl(meta.backdrop, origin) : existingBackdrop,
        // No `existingBackdrop` fallback here — that's a portal-supplied
        // image of unknown resolution, so it can't be trusted as "high-res"
        // the way a TMDB-confirmed backdropHd pick can. Only ever the
        // TMDB pick, or nothing (AmbientBackdrop skips items without it).
        backdrop_hd_path: meta.backdropHd ? proxiedImageUrl(meta.backdropHd, origin) : undefined,
        description: item.description || meta.overview || item.description,
        actors: item.actors || meta.cast || item.actors,
        director: item.director || meta.director || item.director,
        trailer_key: meta.trailerKey || undefined,
      };
    }),
  );
}

// The active profile id, read on almost every request: kept in memory and dropped by any
// write to config_profiles (hooks below), with a minute's lifetime as a safety net.
let activeProfileMemo: { id: number | undefined; at: number } | undefined;
let activeProfileGen = 0; // a read that started before a write never stores its old answer
/** Also when the front door wrote config_profiles itself, which no hook here sees (infra/profileCalls.ts). */
export const clearActiveProfileMemo = () => { activeProfileGen++; activeProfileMemo = undefined; };
// Added on the first read, not at import (the model may not be attached to Sequelize yet).
let activeProfileHooked = false;
function hookActiveProfile(): void {
  if (activeProfileHooked) return;
  activeProfileHooked = true;
  for (const hook of ["afterCreate", "afterBulkCreate", "afterUpdate", "afterBulkUpdate", "afterSave", "afterDestroy", "afterBulkDestroy", "afterUpsert"] as const) {
    ConfigProfile.addHook(hook, `active-profile-memo-${hook}`, clearActiveProfileMemo);
  }
}

export const getActiveProfileId = async () => {
  hookActiveProfile();
  if (activeProfileMemo && Date.now() - activeProfileMemo.at < 60_000) return activeProfileMemo.id;
  const gen = activeProfileGen;
  const activeProfile = await ConfigProfile.findOne({ where: { isActive: true }, attributes: ["id"] });
  if (gen === activeProfileGen) activeProfileMemo = { id: activeProfile?.id, at: Date.now() };
  return activeProfile?.id;
};

// Generates dynamic deterministic keys for parameters
/**
 * Detail answers (a series' seasons, a season's episodes, a movie's files) kept 24 hours.
 * They were written to content_cache but never read back, so every open of a series asked
 * the portal again (seasons, then each season's episodes). The key holds only what decides
 * the answer, not every query parameter a client happens to send. A request for one episode
 * (episodeId) stays live: it refreshes play links.
 */
export const DETAIL_CACHE_MS = 24 * 60 * 60 * 1000;

export function detailCacheKey(type: "movie" | "series", q: { movieId?: any; seasonId?: any; episodeId?: any; page?: any; search?: any }): string | null {
  if (!Number(q.movieId) || q.search || Number(q.episodeId) > 0) return null;
  // The text "0" is a season (the specials), and this key would be that of the season list.
  if (q.seasonId === "0") return null;
  // v2 (2026-10-25): answers cached before then gave a movie's files another title's details.
  return `${type}-detail-v2:${q.movieId}:${q.seasonId || 0}:${q.page || 1}`;
}

/** What a detail answer is kept as. `whole`: it is the title's own list, not a season's. */
export const keptDetail = (origin: string, response: any, seasonId?: any) => ({ origin, ...(seasonId ? {} : { whole: true }), response });

/** Whether a kept answer is for this request: before 2026-12-22 the episodes of season "0" were kept as
 *  the title's own list (they run out within a day). */
export function servesDetail(stored: any, seasonId?: any): boolean {
  const data = stored?.response?.data;
  return !!seasonId || stored?.whole === true || !Array.isArray(data) || !data.some((item: any) => item?.is_episode);
}

/** A stored detail answer, its image addresses moved to `origin` when it was built for another. */
export function rebaseOrigin<T>(stored: { origin?: string; response: T } | any, origin: string): T {
  const response = stored?.response ?? stored;
  const from = stored?.origin as string | undefined;
  if (!from || from === origin) return response;
  return JSON.parse(JSON.stringify(response).split(from).join(origin));
}

export const generateCacheKey = (type: string, queryParams: any): string => {
  const sortedString = JSON.stringify(
    queryParams,
    Object.keys(queryParams).sort(),
  );
  return `${type}_${crypto.createHash("md5").update(sortedString).digest("hex")}`;
};

// origin is the public base URL of this server (reverse-proxy aware), so the
// returned cmd is a complete playable URL that can be copied into any player.
// For BOTH provider types, channel.cmd at this point is the real upstream
// stream URL (for xtream it even embeds the admin's real upstream Xtream
// credentials in plaintext) — never hand that to the client. Route it through
// our own /live.m3u8 behind an opaque token instead.
export const mapChannel = (channel: any, origin: string, userLabel?: string, genreTitle?: string) => {
  let cmdUrl: string;
  let logo = channel.logo || channel.screenshot_uri || "";
  if (userLabel) {
    const token = mintStreamToken(channel.cmd, userLabel, undefined, {
      kind: "live",
      label: channel.name,
      category: genreTitle,
      // Broken-stream tracking: live is recorded only, never auto-hidden.
      itemType: "live",
      itemId: String(channel.id),
      resolve: { cmd: channel.cmd },
    });
    cmdUrl = `${origin}/live.m3u8?t=${token}&id=${channel.id}&proxy=1`;
  } else {
    // No resolved identity — omit the token entirely; /live.m3u8 will 401.
    cmdUrl = `${origin}/live.m3u8?id=${channel.id}&proxy=1`;
  }
  if (isPortal()) {
    // Frontend prefixes non-http values with /api/images — hand it a portal-root path
    logo = channelLogoPath(logo);
  }
  // Whatever's left absolute at this point (an Xtream logo URL, or a Stalker
  // logo that was already absolute) points straight at the real portal/CDN
  // host — proxy it so that host is never sent to the browser. Relative
  // /api/images paths from channelLogoPath above pass through untouched.
  // origin is passed so the result is absolute — the frontend only prefixes
  // *non*-http values with /api/images itself, so leaving our own already
  // /api/images-shaped proxy path relative here would get double-prefixed.
  // A logo the relay is bound to refuse is left out: the apps show the channel's initial.
  logo = isUnservable(logo) ? "" : proxiedImageUrl(logo, origin);
  return {
    ...channel,
    // Same as screenshot_uri: some clients read this one first.
    ...(channel.logo ? { logo } : {}),
    cmd: cmdUrl,
    screenshot_uri: logo,
    isPortal: isPortal(),
  };
};
