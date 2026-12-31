import { setting } from "@/config/settings";
import {
  ArrayData,
  Channel,
  Data,
  EPG_List,
  Genre,
  MoviesApiParams,
  Program,
  Programs,
  Video,
} from "@/types/domain";
import { IProvider } from "@/providers/Provider";
import axios from "axios";
import { initialConfig } from "@/config/server";
import NodeCache from "node-cache";
import { logger } from "@/infra/logger";
import { reasonOf } from "@/infra/logSafe";
import { CircuitBreaker } from "@/streaming/circuitBreaker";
import { requestMetrics, PortalRequestCategory } from "@/services/RequestMetrics";
import { pacedRequest } from "@/services/portalPace";
import { assertAskedHere } from "@/providers/askedHere";
import { noteProvider } from "@/services/ownerNotices";

// Xtream's action names are explicit about what they're for, unlike the Stalker
// portal's shared type:"vod" — so this classification is exact, not best-effort.
function classifyXtreamRequest(params: Record<string, any>): PortalRequestCategory {
  const action = String(params.action || "");
  if (action.includes("live")) return "live";
  if (action.includes("series")) return "series";
  if (action.includes("vod") || action.includes("movie")) return "movie";
  if (action.includes("epg")) return "epg";
  if (!action) return "auth"; // getToken()/getExpiry() call makeRequest({}) with no action
  return "other";
}

function parseDurationToMinutes(durationStr: string | undefined): number {
  if (!durationStr) return 0;
  const parts = durationStr.split(":");
  if (parts.length === 3) {
    const hours = parseInt(parts[0], 10) || 0;
    const minutes = parseInt(parts[1], 10) || 0;
    const seconds = parseInt(parts[2], 10) || 0;
    return hours * 60 + minutes + Math.round(seconds / 60);
  }
  return parseInt(durationStr, 10) || 0;
}

function parseDateTimeToTimestamp(dateTimeStr: string): string {
  if (!dateTimeStr) return "";
  const match = dateTimeStr.match(/^(\d{4})-(\d{2})-(\d{2})\s+(\d{2}):(\d{2}):(\d{2})$/);
  if (match) {
    const [_, year, month, day, hour, minute, second] = match;
    const date = new Date(Date.UTC(
      parseInt(year, 10),
      parseInt(month, 10) - 1,
      parseInt(day, 10),
      parseInt(hour, 10),
      parseInt(minute, 10),
      parseInt(second, 10)
    ));
    return Math.floor(date.getTime() / 1000).toString();
  }
  return Math.floor(new Date(dateTimeStr).getTime() / 1000).toString();
}

function isBase64(str: string): boolean {
  if (!str || typeof str !== "string") return false;
  const base64Regex = /^[A-Za-z0-9+/]+={0,2}$/;
  if (!base64Regex.test(str)) return false;
  if (str.length % 4 !== 0) return false;
  return true;
}

function decodeBase64Safe(str: string): string {
  if (!str) return "";
  try {
    if (isBase64(str)) {
      const decoded = Buffer.from(str, "base64").toString("utf-8");
      const isReadable = /^[\x20-\x7E\s\u00A0-\uFFFD]+$/.test(decoded);
      if (isReadable) {
        return decoded;
      }
    }
  } catch (e) {
    // Ignore error
  }
  return str;
}

// Xtream portals base64-encode EPG titles; guard against plain-text portals
function decodeBase64Title(s: string): string {
  if (!s) return s;
  // If it contains characters outside the base64 alphabet it's already plain text
  if (!/^[A-Za-z0-9+/]+=*$/.test(s)) return s;
  try {
    const decoded = Buffer.from(s, "base64").toString("utf8");
    return decoded || s;
  } catch {
    return s;
  }
}

const PROVIDER_TIMEOUT = () => setting<number>("providerTimeoutMs");

/** How long an answer is kept; something else in the place of a list only so long that not every page view asks. */
const LIST_TTL_S = 6 * 3600;
const PAGE_TTL_S = 60;
const LISTS = new Set(["get_live_categories", "get_live_streams", "get_vod_categories", "get_vod_streams", "get_series_categories", "get_series"]);

export class XtreamClient implements IProvider {
  private baseUrl: string;
  private username: string;
  private password: string;
  private lastRequestTime: number = 0;
  private cache = new NodeCache({ stdTTL: LIST_TTL_S, checkperiod: 60 });
  private inFlight = new Map<string, Promise<any>>();
  private breaker = new CircuitBreaker("XtreamClient");

  // getMovies/getSeries fetch the ENTIRE catalog from the upstream portal (no
  // native server-side pagination in the Xtream protocol) and paginate with an
  // in-memory .slice() — the raw upstream response is already cached by
  // makeRequest(), but every call still redundantly re-runs .map()/.filter()/.sort()
  // over the full list just to return a different 14-item slice. Callers like
  // fetchAllPages() page through category:'*' sequentially (once per page), so a
  // large catalog means that map/filter/sort work repeats total/14 times. Cache
  // the processed (mapped+filtered+sorted, pre-slice) array for a few seconds so
  // a single pagination burst only pays that cost once.
  private processedListCache = new Map<string, { items: any[]; expiresAt: number }>();
  private readonly PROCESSED_LIST_TTL_MS = 10_000;

  private getProcessedList(cacheKey: string): any[] | undefined {
    const entry = this.processedListCache.get(cacheKey);
    if (!entry) return undefined;
    if (entry.expiresAt < Date.now()) {
      this.processedListCache.delete(cacheKey);
      return undefined;
    }
    return entry.items;
  }

  private setProcessedList(cacheKey: string, items: any[]): void {
    // A search's key is mostly never asked again: the old ones go here, or they stay for good.
    for (const [key, entry] of this.processedListCache) if (entry.expiresAt < Date.now()) this.processedListCache.delete(key);
    this.processedListCache.set(cacheKey, { items, expiresAt: Date.now() + this.PROCESSED_LIST_TTL_MS });
  }

  constructor() {
    const protocol = initialConfig.https ? "https" : "http";
    this.baseUrl = `${protocol}://${initialConfig.hostname}:${initialConfig.port}`;
    this.username = initialConfig.username || "";
    this.password = initialConfig.password || "";
  }

  private getApiUrl() {
    return `${this.baseUrl}/player_api.php`;
  }

  private getCacheKey(params: Record<string, any>): string {
    return Object.keys(params)
      .sort()
      .map((key) => `${key}:${params[key]}`)
      .join("|");
  }

  // `cache: false` skips the 6 h response cache: used for get_short_epg, which is fetched once
  // per channel per guide refresh and stored in EpgCache anyway — caching 10k parsed (and, with
  // NodeCache's clone-on-set, copied) EPG responses only held hundreds of MB for 6 h.
  private async makeRequest(params: Record<string, any>, opts: { cache?: boolean } = {}) {
    assertAskedHere();
    this.lastRequestTime = Date.now();
    const useCache = opts.cache !== false;
    const cacheKey = this.getCacheKey(params);
    const cachedData = useCache ? this.cache.get(cacheKey) : undefined;
    if (cachedData !== undefined) {
      return cachedData;
    }

    if (this.breaker.isOpen()) {
      throw new Error("XtreamClient circuit breaker is open — upstream provider is unavailable");
    }

    // Deduplicate: if an identical request is already in-flight, wait for it
    if (this.inFlight.has(cacheKey)) {
      return this.inFlight.get(cacheKey)!;
    }

    const request = pacedRequest(this.baseUrl, () => axios
      .get(this.getApiUrl(), {
        params: {
          username: this.username,
          password: this.password,
          ...params,
        },
        headers: {
          "User-Agent": "VLC/3.0.16 LibVLC/3.0.16",
          Accept: "*/*",
          "Accept-Encoding": "gzip, deflate, br",
        },
        timeout: PROVIDER_TIMEOUT(),
      }))
      .then((response) => {
        this.breaker.recordSuccess();
        // The account's own page says when it ends.
        const account = params.action ? null : response.data?.user_info;
        if (account && typeof account === "object") noteProvider({ ends: account.exp_date ?? null, status: account.status });
        if (useCache) {
          const isPage = LISTS.has(params.action) && !Array.isArray(response.data);
          this.cache.set(cacheKey, response.data, isPage ? PAGE_TTL_S : LIST_TTL_S);
        }
        requestMetrics.record(classifyXtreamRequest(params), "success");
        return response.data;
      })
      .catch((error) => {
        // 429: the portal is up but wants fewer requests (services/portalPace.ts slows down).
        if (!(axios.isAxiosError(error) && error.response?.status === 429)) this.breaker.recordFailure();
        logger.error(`XtreamClient request failed: ${error?.message ?? error}`);
        requestMetrics.record(classifyXtreamRequest(params), "error", axios.isAxiosError(error) ? error.response?.status : undefined);
        throw error;
      })
      .finally(() => {
        this.inFlight.delete(cacheKey);
      });

    this.inFlight.set(cacheKey, request);
    return request;
  }

  /**
   * One title's own answer. A 200 can hold something else (the account refused, an error page): that is
   * a failure, not a title without files or seasons, and it is not kept. `[]` is what PHP makes of none.
   */
  private async titleInfo(params: Record<string, any>): Promise<any> {
    const data = await this.makeRequest(params);
    const isInfo = data && typeof data === "object" && (Array.isArray(data) ? data.length === 0 : ["info", "movie_data", "episodes", "seasons"].some((key) => key in data));
    if (isInfo) return data;
    this.cache.del(this.getCacheKey(params));
    throw new Error(`XtreamClient ${params.action}: the answer is not about a title`);
  }

  /**
   * A list, empty when the provider has none. An error page, or the account refused with status 200, is a
   * failure: as an empty list it would say that everything is gone.
   */
  private async list(params: Record<string, any>): Promise<any[]> {
    const data = await this.makeRequest(params);
    if (Array.isArray(data)) return data;
    throw new Error(`XtreamClient ${params.action}: the answer is no list`);
  }

  async getToken(refreshToken: boolean): Promise<string | null> {
    const data = await this.makeRequest({});
    if (data.user_info && data.user_info.auth === 1) {
      return "valid";
    }
    return null;
  }

  async getExpiry(): Promise<string | null> {
    const data = await this.makeRequest({});
    if (data.user_info && data.user_info.exp_date) {
      const exp = data.user_info.exp_date;
      if (!isNaN(exp)) {
        return new Date(parseInt(exp) * 1000).toLocaleString();
      }
      return exp;
    }
    return null;
  }

  clearCache(): void {
    this.cache.flushAll();
    this.processedListCache.clear();
  }

  async getChannelGroups(): Promise<Data<Genre[]>> {
    const data = await this.list({ action: "get_live_categories" });

    const genres: Genre[] = data.map((item: any) => ({
      id: item.category_id,
      title: item.category_name,
      number: 0,
      alias: item.category_name,
      censored: 0,
    }));
    return { js: genres };
  }

  async getChannels(): Promise<Data<Programs<Channel>>> {
    const data = await this.list({ action: "get_live_streams" });

    const channels: Channel[] = data.map((item: any) => ({
      id: item.stream_id,
      name: item.name,
      cmd: `${this.baseUrl}/live/${this.username}/${this.password}/${item.stream_id}.m3u8`,
      number: item.num,
      logo: item.stream_icon,
      tv_genre_id: item.category_id,
      censored: "0",
    }));

    return {
      js: {
        total_items: channels.length,
        max_page_items: channels.length,
        data: channels,
      },
    };
  }

  async getChannelLink(cmd: string, startTime?: number, endTime?: number): Promise<Data<Program>> {
    return {
      js: {
        id: "0",
        name: "",
        cmd: cmd,
      },
    };
  }

  /** A failure is one, not a channel without a guide: a refresh would store that (content/epg.ts). */
  async getEPG(channelId: string, date?: string): Promise<ArrayData<EPG_List>> {
    try {
      const data = await this.makeRequest({
        action: "get_short_epg",
        stream_id: channelId,
        limit: 24,
      }, { cache: false });

      // An account that has ended gets `{user_info: {auth: 0}}` to every question, with status 200.
      if (!data || typeof data !== "object" || data.user_info) throw new Error("the answer is no guide");
      let listings: any[] = [];
      if (Array.isArray(data)) {
        listings = data;
      } else if (data && Array.isArray(data.epg_listings)) {
        listings = data.epg_listings;
      }

      const epgList: EPG_List[] = listings.map((item: any) => {
        const title = decodeBase64Safe(item.title || "");
        const startTimestamp = item.start_timestamp || (item.start ? parseDateTimeToTimestamp(item.start) : "");
        const stopTimestamp = item.stop_timestamp || (item.end ? parseDateTimeToTimestamp(item.end) : "");

        return {
          start_timestamp: startTimestamp,
          stop_timestamp: stopTimestamp,
          name: title,
        };
      });

      return { js: epgList };
    } catch (error) {
      logger.error(`XtreamClient.getEPG failed for channel ${channelId}: ${reasonOf(error)}`);
      throw error;
    }
  }

  async getMoviesGroups(): Promise<Data<Genre[]>> {
    const data = await this.list({ action: "get_vod_categories" });

    const genres: Genre[] = data.map((item: any) => ({
      id: item.category_id,
      title: item.category_name,
      number: 0,
      alias: item.category_name,
      censored: 0,
    }));
    return { js: genres };
  }

  async getMovies(params: MoviesApiParams): Promise<Data<Programs<Video>>> {
    // Episode file lookup (`/api/v2/movies?movieId=<seriesId>&seasonId=&episodeId=`), the call both
    // clients make before movie-link. On Xtream, movieId here is a SERIES id: falling through to
    // get_vod_info looked up an unrelated movie with that id, so episodes played the wrong file or
    // failed (found 2026-10-18 driving the TV app). Return the episode from get_series_info instead.
    if (params.episodeId && Number(params.episodeId) > 0 && params.movieId) {
      const episode = await this.findEpisode(params.movieId, params.episodeId);
      return { js: { total_items: episode ? 1 : 0, max_page_items: 1, data: episode ? [episode] : [] } };
    }
    if (params.movieId && Number(params.movieId) !== 0) {
      // A failure is the caller's to answer: an empty list would say that the film is gone.
      const data = await this.titleInfo({ action: "get_vod_info", vod_id: params.movieId });

      if (data && data.info) {
        const info = data.info;
        const movieData = data.movie_data || {};
        const extension = info.container_extension || movieData.container_extension || "mp4";

        const video: any = {
          id: params.movieId,
          name: info.name || movieData.name || "",
          cmd: `http://${initialConfig.hostname}:${initialConfig.port}/movie/${this.username}/${this.password}/${params.movieId}.${extension}`,
          screenshot_uri: info.cover_big || info.movie_image || "",
          category_id: info.category_id || "",
          time: info.added ? parseInt(info.added) : 0,
          rating_imdb: info.rating || "0",
          runtime: info.duration_secs
            ? Math.floor(parseInt(info.duration_secs) / 60)
            : info.duration
              ? parseDurationToMinutes(info.duration)
              : 0,
          description: (info.description || info.plot || "").trim() || "No description available",
          director: (info.director || "").trim() || "-",
          actors: (info.actors || info.cast || "").trim() || "-",
          year: (info.releasedate ? info.releasedate.split("-")[0] : "").trim() || "-",
          country: (info.country || "").trim() || "-",
          genres_str: (info.genre || "").trim() || "-",
        };

        return {
          js: {
            total_items: 1,
            max_page_items: 1,
            data: [video],
          },
        };
      }
      return { js: { total_items: 0, max_page_items: 1, data: [] } };
    }

    const reqParams: any = { action: "get_vod_streams" };
    if (params.category && params.category !== "*" && params.category !== "0") {
      reqParams.category_id = params.category;
    }

    const processedKey = `movies:${params.category ?? "*"}:${params.search ?? ""}:${params.sort ?? ""}`;
    let filteredVideos = this.getProcessedList(processedKey);

    if (!filteredVideos) {
      const data = await this.list(reqParams);

      const videos: Video[] = data.map((item: any) => ({
        id: item.stream_id,
        name: item.name,
        cmd: `${this.baseUrl}/movie/${this.username}/${this.password}/${item.stream_id}.${item.container_extension}`,

        screenshot_uri: item.stream_icon,
        category_id: item.category_id,
        time: item.added ? parseInt(item.added) : 0,
        rating_imdb: item.rating,
        runtime: item.duration_secs
          ? Math.floor(parseInt(item.duration_secs) / 60)
          : 0,
      }));

      filteredVideos = params.search
        ? videos.filter((v) =>
            v.name.toLowerCase().includes(params.search!.toLowerCase()),
          )
        : videos;

      if (params.sort) {
        const s = params.sort.toLowerCase();
        if (s === "latest" || s === "added") {
          filteredVideos.sort((a, b) => b.time - a.time);
        } else if (s === "oldest") {
          filteredVideos.sort((a, b) => a.time - b.time);
        } else if (s === "alphabetic" || s === "name") {
          filteredVideos.sort((a, b) => a.name.localeCompare(b.name));
        }
      }

      this.setProcessedList(processedKey, filteredVideos);
    }

    const page = params.page ? Number(params.page) : 1;
    const limit = 14; // Items per page
    const startIndex = (page - 1) * limit;
    const paginatedVideos = filteredVideos.slice(startIndex, startIndex + limit);

    return {
      js: {
        total_items: filteredVideos.length,
        max_page_items: limit,
        data: paginatedVideos,
      },
    };
  }

  async getMovieLink(params: {
    series: string;
    id: number;
    download: number;
  }): Promise<any> {
    let extension = "mp4";
    try {
      const data = await this.makeRequest({
        action: "get_vod_info",
        vod_id: params.id,
      });
      if (data) {
        if (data.movie_data && data.movie_data.container_extension) {
          extension = data.movie_data.container_extension;
        } else if (data.info && data.info.container_extension) {
          extension = data.info.container_extension;
        }
      }
    } catch (e) {
      logger.error(`Error fetching movie container extension: ${e}`);
    }
    const url = `${this.baseUrl}/movie/${this.username}/${this.password}/${params.id}.${extension}`;

    return {
      js: {
        cmd: url,
      },
    };
  }

  async getSeriesGroups(): Promise<Data<Genre[]>> {
    const data = await this.list({ action: "get_series_categories" });

    const genres: Genre[] = data.map((item: any) => ({
      id: item.category_id,
      title: item.category_name,
      number: 0,
      alias: item.category_name,
      censored: 0,
    }));
    return { js: genres };
  }

  /** One episode of a series, shaped like getSeries' episode rows; null if not found. */
  private async findEpisode(seriesId: number | string, episodeId: number | string): Promise<Video | null> {
    const data = await this.titleInfo({ action: "get_series_info", series_id: seriesId });
    if (!data?.episodes) return null;
    for (const seasonNum of Object.keys(data.episodes)) {
      const list = data.episodes[seasonNum];
      if (!Array.isArray(list)) continue;
      const ep = list.find((e: any) => String(e.id) === String(episodeId));
      if (!ep) continue;
      const duration = ep.info?.duration_secs
        ? Math.floor(parseInt(ep.info.duration_secs) / 60)
        : ep.info?.duration ? parseDurationToMinutes(ep.info.duration) : 0;
      return {
        id: ep.id,
        name: ep.title || `Episode ${ep.episode_num}`,
        cmd: `${this.baseUrl}/series/${this.username}/${this.password}/${ep.id}.${ep.container_extension || "mp4"}`,
        screenshot_uri: ep.info?.movie_image || data.info?.cover,
        category_id: data.info?.category_id,
        time: duration,
        rating_imdb: data.info?.rating,
        series: [],
        is_episode: 1,
        series_number: parseInt(seasonNum),
        episode_number: parseInt(ep.episode_num),
      } as any;
    }
    return null;
  }

  async getSeries(params: MoviesApiParams): Promise<Data<Programs<Video>>> {
    if (params.movieId && params.seasonId) {
      const data = await this.titleInfo({ action: "get_series_info", series_id: params.movieId });

      const episodes: Video[] = [];
      const seasonNumStr = params.seasonId.toString();

      // Check if data exists and the requested season exists
      if (data && data.episodes && data.episodes[seasonNumStr]) {
        const seasonEpisodes = data.episodes[seasonNumStr];
        
        if (Array.isArray(seasonEpisodes)) {
          seasonEpisodes.forEach((ep: any) => {
            let duration = 0;
            if (ep.info?.duration_secs) {
              duration = Math.floor(parseInt(ep.info.duration_secs) / 60);
            } else if (ep.info?.duration) {
              duration = parseDurationToMinutes(ep.info.duration);
            }

            episodes.push({
              id: ep.id,
              name: ep.title || `Episode ${ep.episode_num}`,
              cmd: `http://${initialConfig.hostname}:${initialConfig.port}/series/${this.username}/${this.password}/${ep.id}.${ep.container_extension || "mp4"}`,
              screenshot_uri: ep.info?.movie_image || data.info?.cover,
              category_id: data.info?.category_id,
              time: duration,
              rating_imdb: data.info?.rating,
              series: [], // Important: Empty for episodes
              is_episode: 1, // Flagging as episode
              series_number: parseInt(seasonNumStr),
              episode_number: parseInt(ep.episode_num),
              // Enriched Metadata
              description: (ep.info?.plot || data.info?.plot || "").trim() || "No description available",
              director: (ep.info?.director || data.info?.director || "").trim() || "-",
              actors: (ep.info?.cast || data.info?.cast || "").trim() || "-",
              genres_str: (data.info?.genre || "").trim() || "-",
              year: (ep.info?.releaseDate ? ep.info.releaseDate.split("-")[0] : (data.info?.releaseDate ? data.info.releaseDate.split("-")[0] : "")).trim() || "-",
              country: (data.info?.country || "").trim() || "-",
            });
          });
        }
      }

      // Apply Pagination (Since UI sends page=1)
      const page = params.page ? Number(params.page) : 1;
      const limit = 14; // Items per page
      const startIndex = (page - 1) * limit;
      const paginatedEpisodes = episodes.slice(startIndex, startIndex + limit);

      return {
        js: {
          total_items: episodes.length,
          max_page_items: limit,
          data: paginatedEpisodes, // Returning ONLY the episodes
        },
      };
    }
    // 1. Handle Series Info (Seasons & Episodes together)
    if (params.movieId && Number(params.movieId) !== 0) {
      const data = await this.titleInfo({ action: "get_series_info", series_id: params.movieId });

      const seasons: Video[] = [];

      if (data && data.episodes) {
        Object.keys(data.episodes).forEach((seasonNum) => {
          const seasonNumber = parseInt(seasonNum);
          const seasonEpisodesRaw = data.episodes[seasonNum];
          const episodesForSeason: Video[] = [];

          if (Array.isArray(seasonEpisodesRaw)) {
            seasonEpisodesRaw.forEach((ep: any) => {
              let duration = 0;
              if (ep.info?.duration_secs) {
                duration = Math.floor(parseInt(ep.info.duration_secs) / 60);
              } else if (ep.info?.duration) {
                duration = parseDurationToMinutes(ep.info.duration);
              }

              episodesForSeason.push({
                id: ep.id,
                name: ep.title || `Episode ${ep.episode_num}`,
                cmd: `${this.baseUrl}/series/${this.username}/${this.password}/${ep.id}.${ep.container_extension || "mp4"}`,
                screenshot_uri: ep.info?.movie_image || data.info?.cover,
                category_id: data.info?.category_id,
                time: duration,
                rating_imdb: data.info?.rating,
                series: [], // Episodes don't have nested series
                is_episode: 1,
                series_number: seasonNumber,
                episode_number: parseInt(ep.episode_num),
              });
            });
          }

          // Push the season with its episodes nested inside the 'series' array
          seasons.push({
            id: seasonNum,
            name: `Season ${seasonNum}`,
            cmd: "",
            screenshot_uri: data.info?.cover,
            category_id: data.info?.category_id,
            time: 0,
            rating_imdb: data.info?.rating,
            series: [], // <-- THIS IS THE FIX! Nesting episodes here
            is_season: 1,
            // Enriched Metadata
            description: (data.info?.plot || "").trim() || "No description available",
            director: (data.info?.director || "").trim() || "-",
            actors: (data.info?.cast || "").trim() || "-",
            genres_str: (data.info?.genre || "").trim() || "-",
            year: (data.info?.releaseDate ? data.info.releaseDate.split("-")[0] : "").trim() || "-",
            country: (data.info?.country || "").trim() || "-",
          });
        });
      }

      return {
        js: {
          total_items: seasons.length,
          max_page_items: seasons.length,
          data: seasons,
        },
      };
    }

    // 2. Handle Series List (Main Directory)
    const reqParams: any = { action: "get_series" };
    if (params.category && params.category !== "*" && params.category !== "0") {
      reqParams.category_id = params.category;
    }

    const processedKey = `series:${params.category ?? "*"}:${params.search ?? ""}:${params.sort ?? ""}`;
    let filteredSeries = this.getProcessedList(processedKey);

    if (!filteredSeries) {
      const data = await this.list(reqParams);

      const series: Video[] = data.map((item: any) => ({
        id: item.series_id,
        name: item.name,
        cmd: "",
        screenshot_uri: item.cover,
        category_id: item.category_id,
        time: item.last_modified
          ? parseInt(item.last_modified)
          : item.added
            ? parseInt(item.added)
            : 0,
        rating_imdb: item.rating,
        series: [],
        is_series: 1,
        // Enriched Metadata
        description: (item.plot || "").trim() || "No description available",
        director: (item.director || "").trim() || "-",
        actors: (item.cast || "").trim() || "-",
        genres_str: (item.genre || "").trim() || "-",
        year: (item.releaseDate ? item.releaseDate.split("-")[0] : "").trim() || "-",
        country: (item.country || "").trim() || "-",
      }));

      filteredSeries = params.search
        ? series.filter((s) =>
            s.name.toLowerCase().includes(params.search!.toLowerCase()),
          )
        : series;

      if (params.sort) {
        const s = params.sort.toLowerCase();
        if (s === "latest" || s === "added") {
          filteredSeries.sort((a, b) => b.time - a.time);
        } else if (s === "oldest") {
          filteredSeries.sort((a, b) => a.time - b.time);
        } else if (s === "alphabetic" || s === "name") {
          filteredSeries.sort((a, b) => a.name.localeCompare(b.name));
        }
      }

      this.setProcessedList(processedKey, filteredSeries);
    }

    const page = params.page ? Number(params.page) : 1;
    const limit = 14; // Items per page
    const startIndex = (page - 1) * limit;
    const paginatedSeries = filteredSeries.slice(startIndex, startIndex + limit);

    return {
      js: {
        total_items: filteredSeries.length,
        max_page_items: limit,
        data: paginatedSeries,
      },
    };
  }

  async getSeriesLink(params: {
    series: string;
    id: number;
    download: number;
    cmd?: string;
  }): Promise<any> {
    let extension = "mp4";
    try {
      const data = await this.makeRequest({
        action: "get_series_info",
        series_id: params.series,
      });
      if (data && data.episodes) {
        for (const seasonNum of Object.keys(data.episodes)) {
          const episodes = data.episodes[seasonNum];
          if (Array.isArray(episodes)) {
            const ep = episodes.find((e: any) => Number(e.id) === Number(params.id));
            if (ep && ep.container_extension) {
              extension = ep.container_extension;
              break;
            }
          }
        }
      }
    } catch (e) {
      logger.error(`Error fetching episode container extension: ${e}`);
    }
    const url = `${this.baseUrl}/series/${this.username}/${this.password}/${params.id}.${extension}`;
    return {
      js: {
        cmd: url,
      },
    };
  }

  async getVodLinkByCmd(cmd: string, series: number = 0): Promise<any> {
    return { js: { cmd } };
  }

  isIdle(thresholdMs: number = 30000) {
    return Date.now() - this.lastRequestTime > thresholdMs;
  }
}
