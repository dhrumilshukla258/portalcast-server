import { serverOpenSubtitlesKey } from "@/content/subtitleKeys";
import { setting } from "@/config/settings";
import axios from "axios";
import { stripReleaseNoise } from "@/content/titleClean";
import { logger } from "@/infra/logger";
import { decryptSecret } from "@/auth/crypto";
import { User } from "@/models/User";
import { noteKey } from "@/services/ownerNotices";

const OS_BASE = "https://api.opensubtitles.com/api/v1";

/** One of OpenSubtitles' own servers (rust/crates/media/src/subtitle_search.rs log_in). */
export const isOpenSubtitles = (host: unknown): host is string => typeof host === "string" && /^([a-z0-9.-]*\.)?opensubtitles\.com$/i.test(host);

/** Calls that send something (a login, a file's number) follow no redirect, as in Rust. */
const POST_ONCE = { timeout: 8000, maxRedirects: 0 };
/** For the others: a redirect to somebody else's server gets neither the key nor the login. */
export const openSubtitlesCall = {
  timeout: 8000,
  beforeRedirect: (next: Record<string, any>) => {
    if (next.protocol === "https:" && isOpenSubtitles(next.hostname)) return;
    for (const name of Object.keys(next.headers)) if (/^(api-key|authorization)$/i.test(name)) delete next.headers[name];
  },
};

/** The headers of every OpenSubtitles API call. */
export function openSubtitlesHeaders(bearerToken?: string, apiKey: string = serverOpenSubtitlesKey()) {
  return {
    "Api-Key": apiKey,
    "Content-Type": "application/json",
    // Never axios's default "application/json, text/plain, */*": OpenSubtitles answers POST
    // /download and /login with an HTML "Error 503" page then (owner 2026-11-13: every
    // download failed while searches worked; with "application/json" the same call gets a link).
    Accept: "application/json",
    // OpenSubtitles requires a descriptive User-Agent identifying the app, not a browser UA.
    "User-Agent": "PortalCast v1",
    ...(bearerToken ? { Authorization: `Bearer ${bearerToken}` } : {}),
  };
}

// Downloads are quota-limited per OpenSubtitles account (20/day free tier, up
// to 1000/day VIP), not per API key — so linked users authenticate with their
// own OpenSubtitles login to draw from their own quota instead of one shared
// pool. The JWT is valid 24h; cached in memory per app-user id and refreshed
// (re-login) on expiry or 401.
interface OSSession {
  token: string;
  baseUrl: string;
  expiresAt: number;
}
const sessionCache = new Map<number, OSSession>();
const SESSION_TTL_MS = 23 * 60 * 60 * 1000; // refresh a little before the real 24h expiry

async function loginOpenSubtitlesUser(username: string, password: string, apiKey: string = serverOpenSubtitlesKey()): Promise<OSSession | null> {
  if (!apiKey) return null;
  try {
    const { data } = await axios.post(
      `${OS_BASE}/login`,
      { username, password },
      { headers: openSubtitlesHeaders(undefined, apiKey), ...POST_ONCE },
    );
    if (!data?.token) return null;
    return {
      token: data.token,
      baseUrl: isOpenSubtitles(data.base_url) ? `https://${data.base_url}/api/v1` : OS_BASE,
      expiresAt: Date.now() + SESSION_TTL_MS,
    };
  } catch (err: any) {
    logger.error(`[OpenSubtitles] login failed for "${username}": ${err?.response?.status ?? ""} ${err?.response?.data ? JSON.stringify(err.response.data) : err?.message}`);
    return null;
  }
}

// Resolves (and caches) a per-user OpenSubtitles session for a linked account.
// Returns null if the user hasn't linked an account or login fails — callers
// fall back to the shared-key anonymous download in that case.
async function getUserSession(appUserId: number, apiKey: string = serverOpenSubtitlesKey()): Promise<OSSession | null> {
  const cached = sessionCache.get(appUserId);
  if (cached && cached.expiresAt > Date.now()) return cached;

  const user = await User.findByPk(appUserId);
  if (!user?.openSubtitlesUsername || !user?.openSubtitlesPasswordEnc) return null;

  let password: string;
  try {
    password = decryptSecret(user.openSubtitlesPasswordEnc);
  } catch (err) {
    logger.error(`[OpenSubtitles] failed to decrypt stored credentials for user ${appUserId}: ${err}`);
    return null;
  }

  const session = await loginOpenSubtitlesUser(user.openSubtitlesUsername, password, apiKey);
  if (session) sessionCache.set(appUserId, session);
  return session;
}

export function forgetOpenSubtitlesSession(appUserId: number): void {
  sessionCache.delete(appUserId);
}

export async function linkOpenSubtitlesAccount(username: string, password: string, apiKey: string = serverOpenSubtitlesKey()): Promise<{ success: boolean; error?: string }> {
  if (!apiKey) return { success: false, error: "No OpenSubtitles API key: add your own key (free at opensubtitles.com/consumers) or ask the admin to set one" };
  const session = await loginOpenSubtitlesUser(username, password, apiKey);
  if (!session) return { success: false, error: "OpenSubtitles login failed — check username/password" };
  return { success: true };
}

export interface SubtitleResult {
  id: string;
  /** OpenSubtitles file id (0 for other sources). Kept for older clients. */
  fileId: number;
  /** What to pass to /api/v2/subtitles/download?id= ("os:<fileId>" | "subdl:<path>"). */
  downloadId: string;
  source: "opensubtitles" | "subdl" | "gestdown" | "jellyfin";
  language: string;
  releaseName: string;
  downloadCount: number;
  /** Made for exactly the file playing (its OpenSubtitles hash matched): timed to it. */
  exactMatch?: boolean;
}

export async function searchSubtitles(params: {
  title: string;
  year?: string;
  season?: number;
  episode?: number;
  language?: string;
  /** The playing file's hash (content/movieHash.ts): matches come back marked and first. */
  moviehash?: string | null;
}, apiKey: string = serverOpenSubtitlesKey()): Promise<SubtitleResult[]> {
  if (!apiKey) return [];

  const query: Record<string, string> = {
    query: stripReleaseNoise(params.title),
    languages: params.language || "en",
  };
  if (params.year) query.year = params.year;
  if (params.season !== undefined) query.season_number = String(params.season);
  if (params.episode !== undefined) query.episode_number = String(params.episode);
  if (params.moviehash && /^[0-9a-f]{16}$/.test(params.moviehash)) query.moviehash = params.moviehash;

  try {
    const { data } = await axios.get(`${OS_BASE}/subtitles`, {
      headers: openSubtitlesHeaders(undefined, apiKey),
      params: query,
      ...openSubtitlesCall,
    });
    // A viewer's own key is not the owner's matter.
    if (apiKey === setting<string>("openSubtitlesKey")) noteKey("opensubtitles", apiKey, false);

    const results: any[] = data?.data || [];
    return results
      .map((r: any) => {
        const file = r.attributes?.files?.[0];
        if (!file) return null;
        return {
          id: r.id,
          fileId: file.file_id,
          downloadId: `os:${file.file_id}`,
          source: "opensubtitles",
          language: r.attributes?.language || "unknown",
          releaseName: r.attributes?.release || r.attributes?.files?.[0]?.file_name || "Subtitle",
          downloadCount: r.attributes?.download_count || 0,
          exactMatch: r.attributes?.moviehash_match === true,
        } as SubtitleResult;
      })
      .filter((r): r is SubtitleResult => r !== null)
      .sort((a, b) => Number(!!b.exactMatch) - Number(!!a.exactMatch) || b.downloadCount - a.downloadCount);
  } catch (err: any) {
    if ([401, 403].includes(err?.response?.status) && apiKey === setting<string>("openSubtitlesKey")) noteKey("opensubtitles", apiKey, true);
    logger.error(`[OpenSubtitles] search failed for "${params.title}": ${err?.response?.status ?? ""} ${err?.response?.data ? JSON.stringify(err.response.data) : err?.message}`);
    return [];
  }
}

// Downloads failing at OpenSubtitles while its search still answers: its download endpoint
// returned "503 Service unavailable" for hours on 2026-11-04, and the shared pool's daily limit
// answers 406. Each top OpenSubtitles result then failed in turn ("Couldn't load that
// subtitle"). For a while after such a failure the search lists other sources' files first
// (downloadableFirst); a download that works again ends it at once.
// Each failure in a row doubles the while, up to 6 hours: with a fixed 15 minutes, OpenSubtitles'
// files were back on top after every quiet spell of the all-day outage, and the first pick failed
// each time (owner 2026-11-04, Ted Lasso on the TV).
const DOWNLOADS_DOWN_FIRST_MS = 15 * 60 * 1000;
const DOWNLOADS_DOWN_MAX_MS = 6 * 60 * 60 * 1000;
let downloadsDownUntil = 0;
let downloadFailuresInARow = 0;

export function openSubtitlesDownloadsFailing(now: number = Date.now()): boolean {
  return now < downloadsDownUntil;
}

/** Records how an OpenSubtitles download went: [status] of the failure, or null when it worked. */
export function noteOpenSubtitlesDownload(status: number | null, sharedPool: boolean, now: number = Date.now()): void {
  if (status === null) { downloadsDownUntil = 0; downloadFailuresInARow = 0; return; }
  // 5xx is the service; 406/429 is the quota or rate limit of the pool everyone shares (a linked
  // account's own limit is that user's alone).
  if (status >= 500 || (sharedPool && (status === 406 || status === 429))) {
    downloadFailuresInARow = Math.min(downloadFailuresInARow + 1, 16);
    const forMs = Math.min(DOWNLOADS_DOWN_MAX_MS, DOWNLOADS_DOWN_FIRST_MS * 2 ** (downloadFailuresInARow - 1));
    downloadsDownUntil = Math.max(downloadsDownUntil, now + forMs);
  }
}

/** [results] with OpenSubtitles' files last while its downloads fail; the order is kept otherwise. */
export function downloadableFirst<T extends { source: string }>(results: T[], osFailing: boolean): T[] {
  if (!osFailing) return results;
  return [...results.filter((r) => r.source !== "opensubtitles"), ...results.filter((r) => r.source === "opensubtitles")];
}

/** The start of an error body for the log (OpenSubtitles' 503 is a whole HTML page). */
function brief(data: unknown): string {
  const s = typeof data === "string" ? data : JSON.stringify(data);
  return s.length > 200 ? `${s.slice(0, 200)}…` : s;
}

// OpenSubtitles gates actual file downloads behind a POST that returns a temporary,
// rate-limited download link — this isn't the final .srt content itself.
// `appUserId`, when provided, draws from that user's own linked OpenSubtitles
// account/quota instead of the shared anonymous (API-key-only) pool.
export async function resolveSubtitleDownloadUrl(fileId: number, appUserId?: number, apiKey: string = serverOpenSubtitlesKey()): Promise<string | null> {
  if (!apiKey) return null;

  const session = appUserId !== undefined ? await getUserSession(appUserId, apiKey) : null;
  const base = session?.baseUrl || OS_BASE;

  try {
    const { data } = await axios.post(
      `${base}/download`,
      { file_id: fileId },
      { headers: openSubtitlesHeaders(session?.token, apiKey), ...POST_ONCE },
    );
    if (data?.link) noteOpenSubtitlesDownload(null, !session);
    return data?.link || null;
  } catch (err: any) {
    // A cached session token may have expired server-side early or been
    // revoked — drop it and retry once anonymously rather than fail outright.
    if (session && err?.response?.status === 401 && appUserId !== undefined) {
      sessionCache.delete(appUserId);
      logger.warn(`[OpenSubtitles] linked session for user ${appUserId} rejected (401) — retrying anonymously`);
      try {
        const { data } = await axios.post(`${OS_BASE}/download`, { file_id: fileId }, { headers: openSubtitlesHeaders(undefined, apiKey), ...POST_ONCE });
        if (data?.link) noteOpenSubtitlesDownload(null, true);
        return data?.link || null;
      } catch (again: any) {
        // What the pool all share answered counts against it; the error below is the session's.
        const status = Number(again?.response?.status) || 0;
        if (status) noteOpenSubtitlesDownload(status, true);
      }
    }
    const status = Number(err?.response?.status) || 0;
    if (status) noteOpenSubtitlesDownload(status, !session);
    logger.error(`[OpenSubtitles] download resolve failed for fileId=${fileId}: ${status || ""} ${err?.response?.data ? brief(err.response.data) : err?.message}`);
    return null;
  }
}
