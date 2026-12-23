// Episode stills, titles, descriptions and runtimes from TMDB for a season's episode
// list. Stalker portals send episodes as "Episode 13. Friends and Family" with the series
// poster (or nothing) as the still and no description; TMDB has a proper still, name,
// overview and runtime per episode, keyed by season and episode number.
//
// The season number is not in the episode request (clients send the portal's opaque
// seasonId), so it is remembered from the season list the client fetched just before
// (rememberSeasonNumbers) or sent explicitly as `seasonNumber`.

import { askTitles, titlesByRust } from "@/content/titlesFromRust";
import { Op } from "sequelize";
import { ContentMeta } from "@/models/ContentMeta";
import { xtreamCache } from "@/services/xtreamCache";
import { fetchTvSeasonAsked, TmdbEpisode } from "@/content/tmdb";
import { proxiedImageUrl } from "@/providers/portalAssets";
import { logger } from "@/infra/logger";

// ---- season numbers ------------------------------------------------------------------
const MAX_REMEMBERED_SEASONS = 20_000;
const seasonNumbers = new Map<string, number>();
const SEASON_IN_NAME = /\bseason\s*:?\s*(\d{1,3})\b/i;

/** "Season 5. Kim's Convenience : Season 05" -> 5; null when the name carries no number. */
export function seasonNumberOf(item: any): number | null {
  const explicit = Number(item?.season_number ?? item?.number);
  if (explicit > 0) return explicit;
  const name = String(item?.name || item?.title || "");
  const m = SEASON_IN_NAME.exec(name);
  if (m) return Number(m[1]);
  const d = /(\d{1,3})\b/.exec(name);
  return d ? Number(d[1]) : null;
}

/** Called with a series' season list on the way out, so the episode request can be mapped. */
export function rememberSeasonNumbers(items: any[]): void {
  for (const item of items) {
    const id = item?.id;
    if (id == null) continue;
    const n = seasonNumberOf(item);
    if (!n) continue;
    if (seasonNumbers.size >= MAX_REMEMBERED_SEASONS) seasonNumbers.delete(seasonNumbers.keys().next().value as string);
    seasonNumbers.set(String(id), n);
  }
}

// ---- episode numbers (same rules as the TV app's EpisodeInfo) ------------------------
const SXXEYY = /\bS\d{1,2}\s*E(\d{1,4})\b/i;
const LEADING_EPISODE = /^\s*(?:episode|ep\.?|e)\s*(\d{1,4})\s*(?:[.:\-–—)]\s*)?/i;
const LEADING_NUMBER = /^\s*(\d{1,4})\s*[.:\-–—)]\s+/;

export function episodeNumberOf(item: any): number | null {
  const name = String(item?.name || item?.title || "");
  for (const re of [SXXEYY, LEADING_EPISODE, LEADING_NUMBER]) {
    const m = re.exec(name);
    if (m) return Number(m[1]);
  }
  const n = Number(item?.episode_num ?? item?.episode_number ?? item?.series_number);
  return n > 0 ? n : null;
}

/** The name without its "Episode 13." / "S01E13" / "13." prefix. */
function strippedTitle(name: string): string {
  return name
    .replace(SXXEYY, " ")
    .replace(LEADING_EPISODE, "")
    .replace(LEADING_NUMBER, "")
    .replace(/\s+/g, " ")
    .trim()
    .replace(/^[\-–—:.\s]+/, "");
}

const SEASON_ONLY = /^(?:season|s)\s*:?\s*\d{1,3}(?:\s*(?:[-–—]|to)\s*(?:\d{1,3}|current))?$/i;
const SHOW_AND_SEASON = /^.+?\s*[:\-–—|]\s*(?:season|s)\s*:?\s*\d{1,3}(?:\s*(?:[-–—]|to)\s*(?:\d{1,3}|current))?$/i;
const GENERIC_EPISODE = /^(?:ep\.?|episode)\s*\d+$/i;

/**
 * True for titles that say nothing: empty, "Ep. 1294", a date ("25-07-2026"),
 * a bare season ("Season 1"), or a show+season stamp ("The Big Bang Theory: Season 1").
 */
export function isPlaceholderTitle(stripped: string): boolean {
  return (
    !stripped ||
    /^[\d\s.\-–—:\/]+$/.test(stripped) ||
    GENERIC_EPISODE.test(stripped) ||
    SEASON_ONLY.test(stripped) ||
    SHOW_AND_SEASON.test(stripped)
  );
}

/** Titles stamped on 3+ episodes of one season (lower-cased, without the episode number). */
function repeatedTitlesOf(items: any[]): Set<string> {
  const counts = new Map<string, number>();
  for (const item of items) {
    const s = strippedTitle(String(item?.name || item?.title || "")).toLowerCase();
    if (s) counts.set(s, (counts.get(s) ?? 0) + 1);
  }
  const out = new Set<string>();
  for (const [key, count] of counts) if (count >= 3) out.add(key);
  return out;
}

/**
 * Names that are only the show and season ("Roadies: Season 1", "Season 4") or the same
 * title on 3+ episodes become plain "Episode N", whether or not TMDB knows the season, so no
 * client shows the season's stamp as every episode's title. Dates and real titles stay.
 */
export function plainEpisodeNames(items: any[]): any[] {
  const repeated = repeatedTitlesOf(items);
  return items.map((item) => {
    const n = episodeNumberOf(item);
    if (!n) return item;
    const stripped = strippedTitle(String(item?.name || item?.title || ""));
    if (!stripped) return item;
    if (!(SEASON_ONLY.test(stripped) || SHOW_AND_SEASON.test(stripped) || repeated.has(stripped.toLowerCase()))) return item;
    const out: any = { ...item, name: `Episode ${n}` };
    if (item.title) out.title = out.name;
    return out;
  });
}

/** Pure episode enrichment step, shared with tests. */
export function applyTmdbEpisodes(items: any[], episodes: TmdbEpisode[], origin?: string): any[] {
  const byNumber = new Map(episodes.map((e) => [e.number, e]));
  // When a portal stamps the same show/season string onto 3+ episodes in a season,
  // treat it as a placeholder so TMDB's real episode names take over.
  const repeatedTitles = repeatedTitlesOf(items);

  return items.map((item) => {
    const n = episodeNumberOf(item);
    const e = n ? byNumber.get(n) : undefined;
    if (!e) return item;
    const name = String(item.name || item.title || "");
    const stripped = strippedTitle(name);
    const out: any = { ...item };
    if (e.still && !item.local_still) out.screenshot_uri = proxiedImageUrl(e.still, origin);
    if (!String(item.description || "").trim() && e.overview) out.description = e.overview;
    if (e.name && (isPlaceholderTitle(stripped) || repeatedTitles.has(stripped.toLowerCase()))) {
      const tmdbName = e.name.trim();
      out.name = GENERIC_EPISODE.test(tmdbName) ? `Episode ${n}` : `Episode ${n}. ${tmdbName}`;
      if (item.title) out.title = out.name;
    }
    if (!(Number(item.time) > 0) && e.runtime) out.time = String(e.runtime);
    if (e.airDate && !item.air_date) out.air_date = e.airDate;
    return out;
  });
}

// ---- TMDB lookups --------------------------------------------------------------------
async function tmdbIdForSeries(seriesId: string | number): Promise<number | null> {
  const row = (await ContentMeta.findByPk(`series_${seriesId}`, { attributes: ["tmdbId", "groupKey"], raw: true })) as any;
  if (row?.tmdbId) return Number(row.tmdbId);
  // A variant TMDB could not match itself ("Kim's Convenience 2016") shares its group
  // with one that was matched.
  if (row?.groupKey) {
    const sibling = (await ContentMeta.findOne({
      where: { groupKey: row.groupKey, tmdbId: { [Op.ne]: null } },
      attributes: ["tmdbId"],
      raw: true,
    })) as any;
    if (sibling?.tmdbId) return Number(sibling.tmdbId);
  }
  return null;
}

type SeasonCacheValue = TmdbEpisode[] | { _none: true };

/** Keeps what TMDB said of a season; null: that it has none. */
export async function keepSeason(tmdbId: number, season: number, episodes: TmdbEpisode[] | null): Promise<void> {
  const key = `tmdb_tv_season_${tmdbId}_${season}`, value: SeasonCacheValue = episodes ?? { _none: true };
  if (titlesByRust()) {
    // Not kept, it is asked for again at the next view.
    await askTitles("season", { key, value }).catch((e) => logger.warn(`[tmdb] a season was not kept: ${e?.message ?? e}`));
  } else await xtreamCache.set(key, value);
}

async function seasonEpisodes(tmdbId: number, season: number): Promise<TmdbEpisode[] | null> {
  const key = `tmdb_tv_season_${tmdbId}_${season}`;
  const cached = await xtreamCache.get<SeasonCacheValue>(key);
  if (cached) return Array.isArray(cached) ? cached : null;
  const got = await fetchTvSeasonAsked(tmdbId, season);
  // No answer (no key, timeout, 429...): nothing is kept, the next page view asks again.
  if (got.state === "unanswered") return null;
  const episodes = got.state === "found" && got.value.length > 0 ? got.value : null;
  await keepSeason(tmdbId, season, episodes);
  return episodes;
}

/**
 * Fills the episode items of one season from TMDB: a still when TMDB has one (portal
 * episode art is usually the series poster or blank), the description, runtime and, for
 * placeholder names ("Episode 6", a date), the episode title. Items TMDB does not list
 * (specials, mis-numbered) are returned as they are. Never throws: a TMDB problem just
 * leaves the portal's data.
 */
export async function withTmdbEpisodes(
  items: any[],
  seriesId: string | number,
  seasonId: string | number,
  seasonNumberHint: unknown,
  origin?: string,
): Promise<any[]> {
  if (!Array.isArray(items) || items.length === 0) return items;
  items = plainEpisodeNames(items);
  try {
    const season = Number(seasonNumberHint) > 0 ? Number(seasonNumberHint) : seasonNumbers.get(String(seasonId));
    if (!season) return items;
    const tmdbId = await tmdbIdForSeries(seriesId);
    if (!tmdbId) return items;
    const episodes = await seasonEpisodes(tmdbId, season);
    if (!episodes) return items;
    return applyTmdbEpisodes(items, episodes, origin);
  } catch (err: any) {
    logger.warn(`[tmdbEpisodes] series ${seriesId} season ${seasonId}: ${err?.message ?? err}`);
    return items;
  }
}
