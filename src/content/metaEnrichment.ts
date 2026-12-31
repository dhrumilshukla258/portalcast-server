import { storePeople, titleKeyOf } from "@/content/people";
import { askTitles, refuseTitleWrite, titlesByRust } from "@/content/titlesFromRust";
import { withBusyRetry } from "@/infra/busyRetry";
import { lockOf, keepTitle, readKept, keptTitleKey } from "@/content/customArt";
import type { TitleDetails } from "@/content/tmdb";
import { setting } from "@/config/settings";
import { enrichFromOmdb } from "@/content/omdb";
import { syncImdbRatings } from "@/content/imdbRatings";
import { findTvmazeShow } from "@/content/tvmaze";
import { deleteProgressForMedia, sealProgressLinks } from "@/content/viewers";
import { channelOf } from "@/content/titleClean";
import { Op, Transaction } from "sequelize";
import { xtreamCache, catchupScan, forgetLists, isNativeSeriesSource } from "@/services/xtreamCache";
import { askLists, listsByRust } from "@/content/listsFromRust";
import { inBackground } from "@/services/portalPace";
import { serverManager } from "@/serverManager";
import { activeSlot } from "@/config/profileSlots";
import { ofOtherProfile } from "@/providers/profileIds";
import { UserProgress } from "@/models/UserProgress";
import { readGenres } from "@/infra/storage";
import { inHeavyTurn } from "@/infra/heavyTurn";
import { doubtedLists } from "@/services/listDoubts";
import { logger } from "@/infra/logger";
import { lookupMovie, lookupTV, lookupByTmdbId, fetchMetaByTmdbId, TmdbMeta, type TmdbLookup } from "@/content/tmdb";
import { tmdbMetaViaImdb, matchImdb, imdbMatchingOn, imdbBuiltAt, creditsOf, peopleEvidence, portalPeopleHashes, imdbTitleYears, yearDecides, nameFits, type PortalPeople } from "@/content/imdbIndex";
import { themesForKeywordIds } from "@/content/themes";
import { ContentMeta, ContentType, ContentMetaSource } from "@/models/ContentMeta";
import { ContentGenre } from "@/models/ContentGenre";
import { ContentOverride } from "@/models/ContentOverride";
import { replaceTags, removeAllTags, markTagsRepresentative, representativeTagStatements } from "@/content/tags";
import { ContentCountry } from "@/models/ContentCountry";
import { ContentTheme } from "@/models/ContentTheme";
import { SystemConfig } from "@/models/SystemConfig";
import { clearDiscoverCache } from "@/services/discoverCache";
import { mergedKey, mergeProblem, addTitleMerge, removeTitleMerge, listTitleMerges } from "@/content/titleMerges";
import { normalizeTitleKey, stripReleaseNoise, languageOfCategory } from "@/content/titleClean";
import { seasonMarkerOf, seriesBaseKey, withoutSeasonMarker } from "@/content/seasonParts";
import { tmdbQueries, titleYearOf, tmdbReachable } from "@/content/tmdb";

/**
 * The key language/format variants of one title share: the cleaned name plus, when TMDB
 * matched it, the TMDB id (else the year). Both must agree, so "Kim's Convenience" and
 * "Kim's Convenience 2016" (same name once the glued-on year is gone, same TMDB show) are
 * one title with two versions, while two different titles that an old search wrongly gave
 * the same TMDB id ("Officer" and "An Officer and a Gentleman") stay separate. Grouping by
 * TMDB id alone merged 2,456 such groups on the live catalog (2026-10-20).
 */
const TRAILING_YEAR = /[\s_\-]*[(\[]?(?:19|20)\d{2}[)\]]?\s*$/;
export function groupKeyFor(type: ContentType, name: string, year: string | null | undefined, tmdbId?: number | null, categoryId?: string | null): string {
  // Titles the admin merged into another (content/titleMerges.ts) take that title's group.
  return mergedKey(naturalGroupKeyFor(type, name, year, tmdbId, categoryId));
}

/** The group a title has by its own name, year and match, before any merge by the admin. */
export function naturalGroupKeyFor(type: ContentType, name: string, year: string | null | undefined, tmdbId?: number | null, categoryId?: string | null): string {
  // A series' season parts ("Lost: Season 2", "Mylanchi S07") share their show's key
  // (content/seasonParts.ts). Parts TMDB did not match have no year in common (each season
  // aired in its own): theirs is the show's name in its provider category.
  const marker = type === "series" ? seasonMarkerOf(name) : null;
  if (!tmdbId) {
    if (marker && categoryId) return `${type}:${foldKeyPunctuation(marker.base)}:cat${categoryId}`;
    return `${type}:${foldKeyPunctuation(normalizeTitleKey(name))}:${year || ""}`;
  }
  const key = foldKeyPunctuation(marker ? marker.base : normalizeTitleKey(name));
  const noYear = key.replace(TRAILING_YEAR, "").trim() || key;
  return `${type}:${noYear}:tmdb${tmdbId}`;
}

/**
 * A group key's name without the punctuation copies of one title spell differently: dashes
 * ("Golmaal - Fun Unlimited", "Golmaal – Fun Unlimited", the library's "Golmaal: Fun
 * Unlimited" were three titles, owner 2026-11-03), apostrophes (straight, curly, or lost to a
 * bad encoding: "Don't", "Don’t", "Don�t"), and "!", "?", ".", ",". The name stays in the key:
 * it keeps a wrong TMDB match ("Half" matched to a Harry Potter film) out of the real title.
 */
export function foldKeyPunctuation(key: string): string {
  const folded = key
    .replace(/['’‘`´�]/g, "")
    .replace(/[!?.,]+/g, "")
    .replace(/[-‐‑‒–—―−]+/g, " ")
    .replace(/\s+/g, " ")
    .trim();
  return folded || key;
}

/** The cleaned name shown for a title; a series' season marker is left out (one show). */
export function displayNameOf(type: string, name: string): string {
  const cleaned = stripReleaseNoise(name);
  return type === "series" ? withoutSeasonMarker(cleaned) : cleaned;
}

// Single catch-all genre tag for titles whose only "genre" signal is a
// provider category label (e.g. "Hindi Web Series", "Urdu Tv Show") — the
// provider's genres_str/genre field is literally its category name, a
// <language> + <content-format> label, never a real genre. These are
// typically the exact regional titles TMDB has no match for at all, so
// dropping them to zero genres would make them unreachable via the genre
// facet entirely — tagging them into one dedicated bucket instead keeps them
// reachable via a single clean filter chip rather than leaking dozens of
// distinct noise values into the genre facet.
export const UNCATEGORIZED_GENRE = "Uncategorized";

function resolveFallbackGenres(fallbackGenres: string[]): string[] {
  return fallbackGenres.length > 0 ? [UNCATEGORIZED_GENRE] : [];
}

// Same pace as the existing warmSeriesInfoCache() TMDB/portal throttle in xtreamCache.ts —
// a full-catalog backfill (100k+ movies) at this rate takes hours, which is expected and
// why this only ever runs on manual trigger, never automatically.
const THROTTLE_MS = 350;
const LOG_EVERY = 500;

function sleep(ms: number): Promise<void> {
  return new Promise((r) => setTimeout(r, ms));
}

function extractYear(str: any): string {
  const m = String(str || "").match(/\b(19|20)\d{2}\b/);
  return m ? m[0] : "";
}

function splitList(raw: any): string[] {
  return String(raw || "")
    .split(",")
    .map((s) => s.trim())
    .filter(Boolean);
}


interface Resolved {
  poster: string | null;
  backdrop: string | null;
  backdropHd: string | null;
  year: string;
  originalLanguage: string | null;
  tmdbId: number | undefined;
  source: ContentMetaSource;
  genres: string[];
  countries: string[];
  themes: string[];
  cast: string | null;
  director: string | null;
  overview: string | null;
  rating: number | null;
  ratingCount: number | null;
  imdbId: string | null;
  trailerKey: string | null;
  details: TitleDetails | null;
  /**
   * TMDB could not be asked (no key, timeout, 401/429/5xx): this is the portal's own data and
   * says nothing about the title. It is stored without enrichedAt and nothing is cached, so
   * the title is asked again in a later run.
   */
  unanswered?: boolean;
  /** With `unanswered`: found for another year of the name (forgetIfAnother); the title stays open and noted. */
  isOld?: boolean;
}

/** More than 2 % of a step's titles (and at least 10) got no answer: the step is not done. */
export const tooManyOpen = (open: number, total: number): boolean => open >= 10 && open > total * 0.02;

/** In a row without an answer from TMDB, a pass ends (one log line); see resolveMeta. */
export const NO_ANSWER_LIMIT = 10;

/**
 * Counts the titles in a row TMDB gave no answer for during one pass. An answer, found or none,
 * starts the count again. After [NO_ANSWER_LIMIT] the pass is [stopped]: it asks no more, titles
 * not in the catalog yet are stored from the portal's data (still visible), the rest wait.
 */
export class AskState {
  misses = 0;
  stopped = false;
  constructor(private readonly pass: string) {}
  answered(): void { this.misses = 0; }
  /**
   * One more title without an answer. At the limit TMDB is asked whether it answers at all
   * (/configuration): if it does, the titles were refused one by one (a name it always refuses,
   * a slow one) and the count starts again; if not, the pass ends.
   */
  async missed(reason: string): Promise<void> {
    if (++this.misses < NO_ANSWER_LIMIT || this.stopped) return;
    if (await tmdbReachable()) { this.misses = 0; return; }
    this.stopped = true;
    logger.warn(`[MetaEnrich] ${this.pass}: ${NO_ANSWER_LIMIT} titles in a row without an answer from TMDB (${reason}); asking no more in this pass, the open titles are tried in the next run`);
  }
}

/** The portal's own plot, when it is a real sentence ("-" and blanks are not). */
function portalPlot(item: any): string | null {
  const p = String(item?.plot ?? item?.description ?? "").trim();
  return p && p !== "-" && p.toLowerCase() !== "no description available" ? p : null;
}

// TMDB is the only source for original_language (no provider ever supplies it) and themes
// (TMDB keywords), so it's always attempted — provider genre/country only fills in when
// TMDB has no match at all, not used as a reason to skip the TMDB call.
async function resolveMeta(
  kind: "movie" | "tv",
  cacheKey: string,
  name: string,
  year: string,
  fallbackGenres: string[],
  fallbackCountries: string[],
  fallbackPoster: string | null,
  fallbackOverview: string | null = null,
  /** The portal's director and cast, as evidence for IMDb matching (content/imdbIndex.ts). */
  people?: PortalPeople,
  /** The pass this belongs to; when it is stopped, TMDB is not asked (see AskState). */
  ask?: AskState,
  /** TMDB is asked whatever is kept, which goes only when there is an answer. */
  anew = false,
): Promise<Resolved> {
  const startedWith = await xtreamCache.get<TmdbMeta | { _not_found: true }>(cacheKey);
  let tmdb = anew ? undefined : startedWith;

  // tmdb_movie_*/tmdb_tv_* cache keys are shared with the pre-existing on-demand detail-page
  // lookups (routes/stalkerV2/shared.ts), which have populated
  // this cache since long before genres/countries/keywordIds/originalLanguage existed on
  // TmdbMeta. A cache hit can be one of those older entries missing every field this session
  // added. Since genre/language/theme IS the entire point of enrichment, silently accepting
  // a poster-only legacy entry would permanently leave that title without them (xtreamCache
  // entries don't expire on plain .get() reads) — treat a legacy-shaped hit as a miss and
  // re-fetch fresh instead of degrading quietly.
  const isLegacyShape = tmdb && !("_not_found" in tmdb) && (!("originalLanguage" in tmdb) || !("releaseYear" in tmdb) || !("rating" in tmdb) || !("imdbId" in tmdb) || !("details" in tmdb));
  const withoutTmdb = (unanswered: boolean): Resolved => ({
    poster: fallbackPoster,
    backdrop: null,
    backdropHd: null,
    year,
    originalLanguage: null,
    tmdbId: undefined,
    source: fallbackGenres.length > 0 || fallbackCountries.length > 0 ? "provider" : "none",
    genres: resolveFallbackGenres(fallbackGenres),
    countries: fallbackCountries,
    themes: [],
    cast: null,
    director: null,
    overview: fallbackOverview,
    rating: null,
    ratingCount: null,
    imdbId: null,
    trailerKey: null,
    details: null,
    ...(unanswered ? { unanswered: true } : {}),
  });
  if (!tmdb || isLegacyShape) {
    if (ask?.stopped) return withoutTmdb(true);
    // IMDb first when it is on (content/imdbIndex.ts); otherwise, or when it finds nothing, the
    // TMDB search as before.
    const got: TmdbLookup = (await tmdbMetaViaImdb(kind, name, year, people)) ?? (kind === "movie" ? await lookupMovie(name, year) : await lookupTV(name, year));
    if (got.state === "unanswered") {
      // Neither stored nor cached: the title stays open.
      await ask?.missed(got.reason);
      return withoutTmdb(true);
    }
    ask?.answered();
    tmdb = got.state === "found" ? got.value : { _not_found: true };
    // An admin's "Fix match" may have stored its answer while TMDB was being asked: that one stays.
    const now = await xtreamCache.get<any>(cacheKey);
    const sig = (x: any) => (x ? ("_not_found" in x ? "none" : String(x.tmdbId)) : "");
    if (now && ("_not_found" in now || "details" in now) && sig(now) !== sig(startedWith)) tmdb = now;
    else await xtreamCache.set(cacheKey, tmdb);
    await sleep(THROTTLE_MS);
  }

  if (tmdb && !("_not_found" in tmdb)) {
    return {
      poster: tmdb.poster || fallbackPoster,
      backdrop: tmdb.backdrop || null,
      backdropHd: tmdb.backdropHd || null,
      // Prefer TMDB's own resolved release year over whatever (if anything)
      // was extracted from the raw provider title text — two catalog entries
      // for the same real title can differ in whether their raw text had a
      // parseable year at all, which used to silently produce two different
      // groupKeys for what TMDB confirms is the same title.
      year: tmdb.releaseYear || year,
      originalLanguage: tmdb.originalLanguage ?? null,
      tmdbId: tmdb.tmdbId,
      source: "tmdb",
      genres: tmdb.genres.length > 0 ? tmdb.genres : resolveFallbackGenres(fallbackGenres),
      countries: tmdb.countries.length > 0 ? tmdb.countries : fallbackCountries,
      themes: themesForKeywordIds(tmdb.keywordIds),
      cast: tmdb.cast,
      director: tmdb.director,
      overview: tmdb.overview || fallbackOverview,
      rating: tmdb.rating ?? null,
      ratingCount: tmdb.ratingCount ?? null,
      imdbId: tmdb.imdbId ?? null,
      trailerKey: tmdb.trailerKey ?? null,
      details: tmdb.details ?? null,
    };
  }

  return withoutTmdb(false);
}

/**
 * Stores a title. Unless [ignorePin] (the admin's own "Fix match"), nothing is written when the
 * admin has pinned another TMDB id on the row: the pin is read again here, inside the write, so a
 * "Fix match" made while TMDB was being asked is not overwritten.
 */
/**
 * `readAt`: when the caller read the list the title is in; a title hidden since is not made again, only one that
 * is in a list read later. "row": the caller refreshes a row it has read, and one that is gone stays gone.
 */
async function upsertContent(contentId: string, type: ContentType, name: string, resolved: Resolved, categoryId: string, readAt: number | "row", ignorePin = false): Promise<void> {
  // One transaction for the whole title (upsert + all 3 tag replacements)
  // instead of 4+ separate autocommitted writes — SQLite only allows one
  // writer at a time even under WAL, so each separate write is its own
  // chance to collide with a concurrent user-facing write (e.g. a progress
  // save). Batching cuts that from ~4 lock acquisitions per title to 1,
  // without changing what gets written.
  let isNewRow = false;
  await ContentMeta.sequelize!.transaction(async (transaction) => {
    // Custom artwork (content/customArt.ts) survives every refresh: kept aside, put back.
    let before: any = await ContentMeta.findByPk(contentId, { attributes: ["poster", "backdrop", "backdropHd", "logo", "artLocked", "tmdbId", "tmdbIdLocked", "enrichedAt"], transaction });
    if (!ignorePin && before?.tmdbIdLocked && Number(before.tmdbIdLocked) !== Number(resolved.tmdbId ?? 0)) return;
    if (!before) {
      if (readAt === "row") return;
      const gone = await SystemConfig.findByPk(hiddenAtKey(contentId), { transaction });
      if (gone && Number(gone.value) > readAt) return;
      if (gone) await gone.destroy({ transaction });
    }
    if (!resolved.isOld) await SystemConfig.destroy({ where: { key: wasKey(contentId) }, transaction });
    isNewRow = !before;
    // A title hidden earlier had its locks and pin kept aside (removeTitle): they come back with the row.
    const kept = before ? null : await readKept(contentId, transaction);
    if (kept) before = { poster: kept.poster, backdrop: kept.backdrop, backdropHd: kept.backdropHd, logo: kept.logo, artLocked: kept.artLocked };
    const lock = lockOf(before);
    // Matched to a different title (or to none): what only the old title had goes first, so
    // the new one never shows its ratings, trailer or runtime. The backfills fill them again.
    if (before?.tmdbId && !resolved.unanswered && Number(before.tmdbId) !== Number(resolved.tmdbId ?? 0)) {
      await ContentMeta.update(STALE_ON_REMATCH, { where: { id: contentId }, transaction });
    }
    await ContentMeta.upsert({
      id: contentId,
      type,
      name,
      poster: resolved.poster,
      backdrop: resolved.backdrop,
      backdropHd: resolved.backdropHd,
      year: resolved.year,
      originalLanguage: resolved.originalLanguage,
      // Matched to none: the old id goes (its cast and details would come back); no answer keeps it.
      tmdbId: resolved.tmdbId ?? (resolved.unanswered ? before?.tmdbId ?? null : null),
      source: resolved.source,
      // Without an answer from TMDB the title stays open (no enrichedAt, or the one it had).
      ...(kept ? { artLocked: kept.artLocked, tmdbIdLocked: kept.tmdbIdLocked } : {}),
      enrichedAt: resolved.unanswered ? (before?.enrichedAt ?? null) : new Date(),
      // Prefixed with `type` and `year` — a movie and a series sharing the same
      // title (e.g. two completely unrelated "Ride or Die" entries) would
      // otherwise share a groupKey, and so would two totally unrelated shows
      // that happen to reuse a title years apart (e.g. "Bodies" 2004 vs.
      // "Bodies" 2023) — both would get treated as language/format "variants of
      // the same title" by /discover/variants, which only makes sense within
      // one real title. Legitimate variants (same film dubbed into different
      // languages) share the same production year, so this doesn't split those
      // apart. See db/index.ts's one-time migration for existing rows.
      groupKey: groupKeyFor(type, name, resolved.year, resolved.tmdbId, categoryId),
      trimmedName: displayNameOf(type, name),
      portalCategoryId: categoryId,
      cast: resolved.cast,
      director: resolved.director,
      overview: resolved.overview,
      // Only when known: a cached TMDB result from before ratings were stored has none, and
      // must not blank a rating the backfill already wrote.
      ...(resolved.rating != null ? { rating: resolved.rating, ratingCount: resolved.ratingCount } : {}),
      ...(resolved.imdbId ? { imdbId: resolved.imdbId } : {}),
      ...(resolved.trailerKey ? { trailerKey: resolved.trailerKey } : {}),
    }, { transaction });
    if (resolved.details) await storeDetails(contentId, resolved.details, transaction);
    const keep: Record<string, any> = {};
    if (lock.poster) keep.poster = before!.poster;
    if (lock.backdrop) { keep.backdrop = before!.backdrop; keep.backdropHd = before!.backdropHd; }
    if (lock.logo) keep.logo = before!.logo;
    if (Object.keys(keep).length) await ContentMeta.update(keep, { where: { id: contentId }, transaction });
    await replaceTags(ContentGenre, contentId, resolved.genres, { transaction });
    await replaceTags(ContentCountry, contentId, resolved.countries, { transaction });
    await replaceTags(ContentTheme, contentId, resolved.themes, { transaction });
    if (kept) await SystemConfig.destroy({ where: { key: keptTitleKey(contentId) }, transaction });
  });
  // A title that comes back has no hidden note any more (the sweep would count from the first hide).
  if (isNewRow) await forgetHidden(contentId);
}

/** The columns that describe the matched title itself, cleared when the match changes. */
const STALE_ON_REMATCH: Record<string, null> = Object.fromEntries([
  "rating", "ratingCount", "imdbId", "imdbRating", "imdbVotes", "rtRating", "metascore", "omdbCheckedAt", "ratingsCheckedAt",
  "tagline", "ageRating", "runtime", "studios", "collection", "originalTitle", "premiered", "writers", "detailsCheckedAt", "trailerKey", "logo",
].map((k) => [k, null]));

/**
 * Matches and stores one local-library title (content/library): the same TMDB matching and
 * catalog row as an IPTV title, under the "local" category, so it groups with the IPTV
 * versions of the same title. A TMDB id from the folder name, an NFO or "Fix match" is used
 * as is instead of a search. Returns the TMDB id it matched, if any.
 */
export async function enrichLocalTitle(opts: {
  contentId: string;
  type: ContentType;
  name: string;
  year: string | null;
  tmdbId?: number | null;
}): Promise<number | undefined> {
  const kind = opts.type === "movie" ? "movie" : "tv";
  const cacheKey = `tmdb_local_${opts.contentId}_${opts.tmdbId ?? "search"}`;
  const readAt = Date.now();
  const existing = (await ContentMeta.findByPk(opts.contentId, { attributes: ["id", "tmdbId"], raw: true })) as any;
  let unasked: string | null = null; // set: the pinned id got no answer
  if (opts.tmdbId) {
    const cached = await xtreamCache.get<any>(cacheKey);
    if (!cached || (!("_not_found" in cached) && !("imdbId" in cached))) {
      const got = await lookupByTmdbId(kind, opts.tmdbId);
      // No answer: nothing is cached and no search by name (that could keep another title under
      // the pinned id for good). A title already stored is left as it is; a new one is stored open.
      if (got.state === "unanswered") unasked = got.reason;
      else {
        await xtreamCache.set(cacheKey, got.state === "found" ? got.value : { _not_found: true });
        await sleep(THROTTLE_MS);
      }
    }
  }
  if (unasked && existing) throw new Error(`TMDB does not answer (${unasked}); "${opts.name}" is unchanged, try again later`);
  const noSearch = new AskState("library");
  noSearch.stopped = !!unasked;
  const resolved = await resolveMeta(kind, cacheKey, opts.name, opts.year || "", [], [], null, null, undefined, unasked ? noSearch : undefined);
  // A matched title (or one pinned by the admin) must not lose its poster, genres and ratings to
  // portal data; an unmatched one has nothing to lose, so without a key it is stored as before.
  if (resolved.unanswered && existing && (existing.tmdbId || opts.tmdbId)) {
    throw new Error(`TMDB does not answer; "${opts.name}" is unchanged, try again later`);
  }
  await upsertContent(opts.contentId, opts.type, opts.name, resolved, LOCAL_CATEGORY, readAt);
  return resolved.tmdbId;
}

/** The catalog category of every local-library title ("My Library" in the apps). */
export const LOCAL_CATEGORY = "local";

/**
 * Writes a title's detail-page data (tagline, age rating, runtime, studios, collection,
 * logo, writers) and replaces its cast and crew (content_people). Only filled values are
 * written, so a sparse source never blanks what is there.
 */
export async function storeDetails(contentId: string, d: TitleDetails, transaction?: Transaction): Promise<void> {
  const patch: Record<string, any> = { detailsCheckedAt: new Date() };
  if (d.tagline) patch.tagline = d.tagline;
  if (d.ageRating) patch.ageRating = d.ageRating;
  if (d.runtime) patch.runtime = d.runtime;
  if (d.studios.length) patch.studios = d.studios.join(", ");
  if (d.collection) patch.collection = d.collection;
  if (d.originalTitle) patch.originalTitle = d.originalTitle;
  if (d.premiered) patch.premiered = d.premiered;
  const row = await ContentMeta.findByPk(contentId, { attributes: ["id", "type", "tmdbId", "artLocked"], transaction });
  if (d.logo && !lockOf(row).logo) patch.logo = d.logo;
  const writers = d.people.filter((p) => p.kind === "writer").map((p) => p.name);
  if (writers.length) patch.writers = [...new Set(writers)].slice(0, 6).join(", ");
  await ContentMeta.update(patch, { where: { id: contentId }, transaction });
  // Shared by every copy of the title (content/people.ts).
  if (d.people.length && row) await storePeople(titleKeyOf(row as any), d.people, transaction);
}

/**
 * Titles matched before details were stored get them from TMDB again by id, newest first,
 * about 8 a second. A title TMDB answered for is marked (detailsCheckedAt) and never asked
 * again, so a restart resumes where it stopped.
 */
async function backfillDetails(): Promise<void> {
  const rows = (await ContentMeta.findAll({
    where: { tmdbId: { [Op.ne]: null }, detailsCheckedAt: null },
    attributes: ["id", "type", "tmdbId", "year", "isRepresentative"],
    raw: true,
  })) as any[];
  rows.sort((a, b) => (Number(b.year) || 0) - (Number(a.year) || 0) || Number(!!b.isRepresentative) - Number(!!a.isRepresentative));
  let filled = 0;
  for (let i = 0; i < rows.length; i++) {
    const r = rows[i];
    try {
      const meta = await fetchMetaByTmdbId(r.type === "series" ? "tv" : "movie", Number(r.tmdbId));
      if (meta?.details) {
        await withBusyRetry(`[MetaEnrich] details ${r.id}`, () => ContentMeta.sequelize!.transaction({ type: Transaction.TYPES.IMMEDIATE }, async (t) => {
          await storeDetails(r.id, meta.details, t);
          if (meta.trailerKey) await ContentMeta.update({ trailerKey: meta.trailerKey }, { where: { id: r.id }, transaction: t });
        }));
        filled++;
      }
    } catch (e: any) {
      logger.error(`[MetaEnrich] details ${r.id}: ${e.message}`);
    }
    await sleep(120);
    if ((i + 1) % 2000 === 0) logger.info(`[MetaEnrich] details: ${i + 1}/${rows.length} checked, ${filled} filled`);
  }
  logger.info(`[MetaEnrich] details: ${filled} of ${rows.length} titles filled in`);
}

/**
 * A title an admin pinned to a TMDB id (on its row, or kept aside while it was hidden) is looked up by
 * that id, never by name: the answer is cached under [cacheKey] (a cached answer of another id counts as
 * absent). Null: the pass goes on as usual. A stopped state when TMDB did not answer: the title is then
 * stored open from portal data (its pin comes back with it, upsertContent), no search by name.
 */
async function pinnedFirst(contentId: string, kind: "movie" | "tv", cacheKey: string, existing: any): Promise<AskState | null> {
  const pin = Number(existing?.tmdbIdLocked ?? (existing ? 0 : (await readKept(contentId))?.tmdbIdLocked) ?? 0);
  if (!pin) return null;
  const cached = await xtreamCache.get<any>(cacheKey);
  if (cached && !("_not_found" in cached) && Number(cached.tmdbId) === pin && "details" in cached) return null;
  await xtreamCache.delete(cacheKey);
  const got = await lookupByTmdbId(kind, pin);
  if (got.state === "unanswered") { const stop = new AskState("pinned title"); stop.stopped = true; return stop; }
  await xtreamCache.set(cacheKey, got.state === "found" ? got.value : { _not_found: true });
  await sleep(THROTTLE_MS);
  return null;
}

/** What a title was called when it went, as long as an answer of TMDB's or the admin's match is kept for its id. */
const wasKey = (contentId: string) => `title_was:${contentId}`;
const tmdbKeyOf = (contentId: string) => contentId.replace(/^movie_/, "tmdb_movie_").replace(/^series_/, "tmdb_tv_");
async function noteWas(row: ContentMeta): Promise<void> {
  if (!row.name || !(Number(row.tmdbIdLocked) || (await xtreamCache.get(tmdbKeyOf(row.id))))) return;
  await SystemConfig.upsert({ key: wasKey(row.id), value: { name: row.name, year: row.year || null } });
}

/**
 * The provider may give the id of a title that went to another one: another name by the rules, or a year ([year], else the one
 * in the name) more than one away. What was kept for the old one is not the new one's, but the admin's match stays; the
 * log says so, with what else of the admin's hangs on the id. With another name it goes at once: no details are better than another
 * title's. With only another year it goes when there is a new answer. True: that is so, ask anew.
 * Rust: enrich_run.rs forget_if_another.
 */
async function forgetIfAnother(contentId: string, type: ContentType, name: string, year: string, isNew: boolean): Promise<boolean> {
  const was = (await SystemConfig.findByPk(wasKey(contentId)))?.value as { name?: string; year?: string | null } | undefined;
  if (!was?.name) return false;
  const cleaned = (n: string) => naturalGroupKeyFor(type, n, null, 1);
  const [before, now] = [Number(was.year) || 0, Number(year) || titleYearOf(name) || 0];
  const isSameName = cleaned(was.name) === cleaned(name);
  if (isSameName && !(before && now && Math.abs(before - now) > 1)) return false;
  const aside = await readKept(contentId);
  const pin = aside?.tmdbIdLocked ?? Number(((await ContentMeta.findByPk(contentId, { attributes: ["tmdbIdLocked"], raw: true })) as any)?.tmdbIdLocked);
  let isOldKept = false;
  if (!pin) {
    const kept = await xtreamCache.get<any>(tmdbKeyOf(contentId));
    isOldKept = isSameName && !!kept && !("_not_found" in kept) && "details" in kept;
    for (const key of [...(isOldKept ? [] : [tmdbKeyOf(contentId)]), `tmdb_odd:${tmdbKeyOf(contentId)}`, `tvmaze_series_${contentId}`]) await xtreamCache.delete(key);
  }
  // Once: the title has a row when it is asked for again.
  if (isNew) {
    const own = (await ContentOverride.findByPk(contentId, { raw: true })) as any;
    const lock = lockOf(aside);
    const admins = [pin && `match (TMDB ${pin})`, own?.display_name && "name", own?.target_category_id && "category", own?.hidden && "hiding", (lock.poster || lock.backdrop || lock.logo) && "pictures"].filter(Boolean);
    logger.warn(`[MetaEnrich] ${contentId} was "${was.name}" (${was.year ?? "?"}) and is "${name}" now${pin ? "" : ": looked up anew"}${admins.length ? `; it keeps the admin's ${admins.join(", ")}` : ""}`);
  }
  return isOldKept;
}

/** Daily: the notes (wasKey) of ids nothing is kept for any more, and those of a year ago. Rust: cleanup.rs. */
export async function purgeWas(now = Date.now()): Promise<number> {
  const [, about] = await SystemConfig.sequelize!.query(
    `DELETE FROM system_config WHERE key GLOB 'title_was:*' AND (updatedAt < ? OR (
       NOT EXISTS (SELECT 1 FROM system_config k WHERE k.key = 'kept_title:' || substr(system_config.key, 11))
       AND NOT EXISTS (SELECT 1 FROM xtream_cache x WHERE x.key = CASE WHEN system_config.key GLOB 'title_was:series_*'
         THEN 'tmdb_tv_' || substr(system_config.key, 18) ELSE 'tmdb_movie_' || substr(system_config.key, 17) END)))`,
    { replacements: [new Date(now - 365 * 24 * 60 * 60 * 1000)] },
  );
  return Number((about as any)?.changes ?? 0);
}

/** `resolve(true)` asks whatever is kept; without an answer what is kept is taken, and the title stays open. */
async function resolveAnew(isAnew: boolean, isNew: boolean, resolve: (anew: boolean) => Promise<Resolved>): Promise<Resolved> {
  const resolved = await resolve(isAnew);
  return isAnew && isNew && resolved.unanswered ? { ...(await resolve(false)), unanswered: true, isOld: true } : resolved;
}

export async function enrichMovies(ask: AskState): Promise<void> {
  const genres = await readGenres("movie");
  const seen = new Set<string>();
  let processed = 0;

  for (const genre of genres) {
    if (!genre.id || genre.id === "*") continue;
    await inHeavyTurn(`enriching the films of category ${genre.id}`, async () => {
      const listedAt = Date.now();
      const movies = await xtreamCache.get<any[]>(`vod_streams_${genre.id}`);
      if (!movies) return;

      for (const m of movies) {
        const id = String(m.stream_id);
        if (seen.has(id)) continue;
        seen.add(id);

        const contentId = `movie_${id}`;
        const existing = await ContentMeta.findByPk(contentId);
        if (existing?.enrichedAt) continue;
        if (existing && ask.stopped) continue; // open, waits for the next run

        const name = m.name || `Movie_${id}`;
        const year = extractYear(m.year || m.added || "");

        try {
          const isAnew = await forgetIfAnother(contentId, "movie", name, extractYear(m.year), !existing);
          const how = (await pinnedFirst(contentId, "movie", `tmdb_movie_${id}`, existing)) ?? ask;
          const resolved = await resolveAnew(isAnew, !existing, (anew) => resolveMeta(
            "movie",
            `tmdb_movie_${id}`,
            name,
            year,
            splitList(m.genres_str),
            splitList(m.country),
            m.stream_icon || null,
            portalPlot(m),
            { directors: m.director, cast: m.actors, imdbRating: m.rating_imdb },
            how,
            anew,
          ));
          // Open and already in the catalog: nothing new to write. A new title is stored from the
          // portal's data without enrichedAt, so it shows in the lists and is asked again next run.
          if (!(resolved.unanswered && existing)) await upsertContent(contentId, "movie", name, resolved, String(genre.id), listedAt);
        } catch (e: any) {
          logger.error(`[MetaEnrich] movie ${name}: ${e.message}`);
        }

        processed++;
        if (processed % LOG_EVERY === 0) logger.info(`[MetaEnrich] Movies: processed ${processed}`);
      }
    });
  }
  logger.info(`[MetaEnrich] Movies done — processed ${processed}`);
}

async function enrichSeries(ask: AskState): Promise<void> {
  const genres = await readGenres("series");
  const seen = new Set<number>();
  let processed = 0;

  for (const genre of genres) {
    if (!genre.id || genre.id === "*") continue;
    await inHeavyTurn(`enriching the series of category ${genre.id}`, async () => {
      const listedAt = Date.now();
      const seriesList = await xtreamCache.get<any[]>(`series_list_${genre.id}`);
      if (!seriesList) return;

      for (const s of seriesList) {
        const seriesId = s.series_id as number;
        if (!seriesId || seen.has(seriesId)) continue;
        seen.add(seriesId);

        const contentId = `series_${seriesId}`;
        const existing = await ContentMeta.findByPk(contentId);
        if (existing?.enrichedAt) continue;
        if (existing && ask.stopped) continue; // open, waits for the next run

        const name = s.name || `Series_${seriesId}`;
        const year = extractYear(s.releaseDate || "");

        try {
          const isAnew = await forgetIfAnother(contentId, "series", name, year, !existing);
          const how = (await pinnedFirst(contentId, "tv", `tmdb_tv_${seriesId}`, existing)) ?? ask;
          const resolved = await resolveAnew(isAnew, !existing, (anew) => resolveMeta(
            "tv",
            `tmdb_tv_${seriesId}`,
            name,
            year,
            splitList(s.genre),
            splitList(s.country),
            s.cover || null,
            portalPlot(s),
            { directors: s.director, cast: s.cast || s.actors, imdbRating: s.rating_imdb },
            how,
            anew,
          ));
          if (!(resolved.unanswered && existing)) await upsertContent(contentId, "series", name, resolved, String(genre.id), listedAt);
        } catch (e: any) {
          logger.error(`[MetaEnrich] series ${name}: ${e.message}`);
        }

        processed++;
        if (processed % LOG_EVERY === 0) logger.info(`[MetaEnrich] Series: processed ${processed}`);
      }
    });
  }
  logger.info(`[MetaEnrich] Series done — processed ${processed}`);
}

// Flags exactly one row per groupKey (distinct base title, e.g. "ABC") as the
// single representative shown in Discover listings — every language/format
// variant of that title ("ABC Tamil", "ABC South Dub", ...) shares a groupKey
// but only the "best" one (TMDB-sourced preferred, then most complete data)
// is the card users see; the rest are reachable via the variants endpoint.
//
// Done as a plain boolean flag recomputed here, rather than a live SQL GROUP
// BY at query time — SQLite's GROUP BY without an aggregate function picks an
// unspecified row per group, which would make listings' "which variant shows"
// silently inconsistent across queries. A precomputed flag is a plain WHERE
// predicate instead, fully compatible with existing pagination/joins/caching.
//
// Two-step raw SQL (not one query) because the inner correlated subquery
// needs to run to completion and be stable before the outer UPDATE reads it —
// combining "reset all" and "pick winners" into one statement isn't possible
// since SQLite has no single-statement UPSERT-across-groups primitive.
export async function recomputeRepresentatives(): Promise<void> {
  refuseTitleWrite("which titles are shown");
  const sequelize = ContentMeta.sequelize!;
  // One representative per groupKey: TMDB-sourced first, then has a poster, then most
  // recently enriched (id breaks remaining ties, so the choice is deterministic).
  //
  // Computed once into a temp table, then only rows whose flag is actually wrong are
  // written. The previous version reset and rewrote the flag on every content_meta row
  // and every tag row (~540k rows on the live data), on every startup and after every
  // enrichment run: 21–30 s of writes, each also updating every index containing the
  // flag, even when nothing had changed. Measured on a live copy: 3 s on a typical
  // restart (0 rows written), with the identical selection.
  //
  // The tag tables mirror the flag so facet/browse filtering never needs a join back to
  // content_meta (see ContentGenre.ts for the incident that made this necessary).
  // Runs inside one transaction so the temp table and the updates share a connection.
  // IMMEDIATE: the write lock is taken first (waiting its turn). A plain transaction reads
  // for ~3 s and then fails at once with SQLITE_BUSY when it tries to write after another
  // writer (the details backfill, every ~120 ms) committed in between.
  await sequelize.transaction({ type: Transaction.TYPES.IMMEDIATE }, async (transaction) => {
    const q = (sql: string) => sequelize.query(sql, { transaction });
    await q("CREATE TEMP TABLE IF NOT EXISTS `rep_ids` (`id` TEXT PRIMARY KEY) WITHOUT ROWID;");
    await q("DELETE FROM temp.`rep_ids`;");
    await q(`
      INSERT INTO temp.\`rep_ids\` (\`id\`)
      SELECT \`id\` FROM (
        SELECT \`id\`, ROW_NUMBER() OVER (
          PARTITION BY \`groupKey\`
          ORDER BY (\`source\` = 'tmdb') DESC, (\`portalCategoryId\` = 'local') DESC, \`poster\` IS NOT NULL DESC, \`enrichedAt\` DESC, \`id\` ASC
        ) AS rn
        FROM \`content_meta\` WHERE \`groupKey\` IS NOT NULL
      ) WHERE rn = 1;
    `);
    await q("UPDATE `content_meta` SET `isRepresentative` = 1 WHERE `isRepresentative` IS NOT 1 AND `id` IN (SELECT `id` FROM temp.`rep_ids`);");
    await q("UPDATE `content_meta` SET `isRepresentative` = 0 WHERE `isRepresentative` IS NOT 0 AND `id` NOT IN (SELECT `id` FROM temp.`rep_ids`);");
    for (const sql of representativeTagStatements()) await q(sql);
    await q("DELETE FROM temp.`rep_ids`;");
  });
}

// One-time repair for rows enriched before portalCategoryId existed —
// enrichMovies/enrichSeries skip any row with enrichedAt already set, so
// those never pass back through upsertContent() to get it filled in.
// Same "first cached category list containing this id" resolution as
// enrichment itself uses, just done once here instead of per-request (which
// is what routes/stalkerV2/movies.ts and series.ts used to do at click time —
// unreliable there since a stale/duplicate cache entry could win over the
// real current category, e.g. a Discover-opened title playing back with the
// wrong category and showing wrong metadata).
async function backfillPortalCategoryIds(): Promise<void> {
  const missingMovies = await ContentMeta.findAll({
    where: { type: "movie", portalCategoryId: null as any },
    attributes: ["id"],
    raw: true,
  }) as unknown as { id: string }[];
  const missingSeries = await ContentMeta.findAll({
    where: { type: "series", portalCategoryId: null as any },
    attributes: ["id"],
    raw: true,
  }) as unknown as { id: string }[];
  if (missingMovies.length === 0 && missingSeries.length === 0) return;

  logger.info(`[MetaEnrich] Backfilling portalCategoryId for ${missingMovies.length} movies, ${missingSeries.length} series...`);

  if (missingMovies.length > 0) {
    const wanted = new Set(missingMovies.map((r) => r.id.replace(/^movie_/, "")));
    const found = new Map<string, string>();
    const genres = await readGenres("movie");
    for (const genre of genres) {
      if (!genre.id || genre.id === "*" || wanted.size === found.size) continue;
      const movies = await xtreamCache.get<any[]>(`vod_streams_${genre.id}`);
      if (!movies) continue;
      for (const m of movies) {
        const id = String(m.stream_id);
        if (wanted.has(id) && !found.has(id)) found.set(id, String(genre.id));
      }
    }
    for (const [id, categoryId] of found) {
      await ContentMeta.update({ portalCategoryId: categoryId }, { where: { id: `movie_${id}` } });
    }
  }

  if (missingSeries.length > 0) {
    const wanted = new Set(missingSeries.map((r) => r.id.replace(/^series_/, "")));
    const found = new Map<string, string>();
    const genres = await readGenres("series");
    for (const genre of genres) {
      if (!genre.id || genre.id === "*" || wanted.size === found.size) continue;
      const seriesList = await xtreamCache.get<any[]>(`series_list_${genre.id}`);
      if (!seriesList) continue;
      for (const s of seriesList) {
        const id = String(s.series_id);
        if (wanted.has(id) && !found.has(id)) found.set(id, String(genre.id));
      }
    }
    for (const [id, categoryId] of found) {
      await ContentMeta.update({ portalCategoryId: categoryId }, { where: { id: `series_${id}` } });
    }
  }

  logger.info("[MetaEnrich] portalCategoryId backfill complete.");
}

// Targeted refresh for rows enriched before the images-aware tmdb.ts existed
// (or that just never turned up a qualifying backdrop last time) — unlike
// enrichMovies/enrichSeries, which skip any row that already has enrichedAt
// set, this is the one pass that revisits already-enriched rows, and it only
// ever touches backdrop/backdropHd. Uses the tmdbId already stored on the row
// (source: "tmdb") to fetch straight by id — no search step, no risk of a
// re-search matching a different title than what's already there — and only
// requests images (via fetchMetaByTmdbId -> fetchDetail's append_to_response)
// rather than re-deriving genres/countries/themes, which this pass has no
// reason to touch. Same THROTTLE_MS pace as the rest of enrichment, so this
// is expected to take a while over a large catalog — it's the same
// manual-trigger-only, run-when-convenient tradeoff as everything else here.
async function backfillBackdrops(): Promise<void> {
  // backdropCheckedAt (not backdropHd) is the "already handled" signal — a
  // null backdropHd alone can't tell "never checked" apart from "checked,
  // TMDB genuinely has no HD backdrop for this title," which used to make
  // every run re-fetch the same permanently-backdrop-less rows forever.
  const missing = (await ContentMeta.findAll({
    where: { backdropCheckedAt: null as any, source: "tmdb", artLocked: null as any },
    attributes: ["id", "type", "tmdbId"],
    raw: true,
  })) as unknown as { id: string; type: ContentType; tmdbId: number | null }[];
  const candidates = missing.filter((r) => r.tmdbId);
  if (candidates.length === 0) return;

  logger.info(`[MetaEnrich] Refreshing HD backdrop for ${candidates.length} rows...`);
  let updated = 0;
  for (const row of candidates) {
    try {
      const kind = row.type === "movie" ? "movie" : "tv";
      const meta = await fetchMetaByTmdbId(kind, row.tmdbId!);
      await sleep(THROTTLE_MS);
      // No result at all (API error/transient failure) is left unchecked so a
      // later run retries it — only a successful fetch (whether or not it
      // actually has a backdrop) counts as "checked" and stops future retries.
      if (!meta) continue;
      const updates: any = { backdropCheckedAt: new Date() };
      if (meta.backdrop || meta.backdropHd) {
        updates.backdrop = meta.backdrop || null;
        updates.backdropHd = meta.backdropHd || null;
        updated++;
      }
      await ContentMeta.update(updates, { where: { id: row.id } });
    } catch (e: any) {
      logger.error(`[MetaEnrich] backdrop refresh failed for ${row.id}: ${e.message}`);
    }
  }
  logger.info(`[MetaEnrich] HD backdrop refresh complete — updated ${updated}/${candidates.length} rows.`);
}

/** Titles hidden by an open that someone has progress of, until the sweep decides (sweepHiddenProgress):
 *  { "movie_5": { category, at } }. */
const HIDDEN_KEY = "hidden_titles";
type HiddenTitles = Record<string, { category: string; at: number }>;
let hiddenTail: Promise<unknown> = Promise.resolve();
/** Changes the record, one change at a time. */
function changeHidden(change: (hidden: HiddenTitles) => void): Promise<void> {
  const next = hiddenTail.then(async () => {
    const row = await SystemConfig.findByPk(HIDDEN_KEY);
    const hidden: HiddenTitles = { ...((row?.value as any) ?? {}) };
    change(hidden);
    await SystemConfig.upsert({ key: HIDDEN_KEY, value: hidden });
  });
  hiddenTail = next.catch(() => undefined);
  return next;
}

/** When a title was hidden, whether anyone has progress of it or not: one row per title. A pass that read its list
 *  before that must not make the title's row again (upsertContent). Gone when the title is back, or after a month. */
const hiddenAtKey = (contentId: string) => `hidden_at:${contentId}`;
const HIDDEN_AT_KEPT_MS = 30 * 24 * 60 * 60 * 1000;
/** A scan takes the titles it hides out of their list only after the last of them: until then the list still has them. */
const SCAN_WRITES_MS = 10 * 60 * 1000;
async function noteHiddenAt(contentId: string, at: number): Promise<void> {
  await SystemConfig.upsert({ key: hiddenAtKey(contentId), value: at });
  await SystemConfig.destroy({ where: { key: { [Op.like]: hiddenAtKey("%") }, updatedAt: { [Op.lt]: new Date(Date.now() - HIDDEN_AT_KEPT_MS) } } });
}

/** Ends the hidden note of a title (it is back), when it has one. */
async function forgetHidden(contentId: string): Promise<void> {
  const hidden = ((await SystemConfig.findByPk(HIDDEN_KEY))?.value ?? {}) as unknown as HiddenTitles;
  if (hidden[contentId]) await changeHidden((h) => { delete h[contentId]; });
}

const rawIdOf = (contentId: string) => contentId.replace(/^(movie|series)_/, "");
const listKeyOf = (contentId: string, category: string) => `${contentId.startsWith("movie_") ? "vod_streams_" : "series_list_"}${category}`;
const listHas = (contentId: string, list: any[]) => list.some((item) => String(contentId.startsWith("movie_") ? item.stream_id : item.series_id) === rawIdOf(contentId));

/**
 * Takes a title out of Discover (its content_meta row and tags) and out of its category's list, which
 * browsing and search read. Called when opening it found nothing (routes/stalkerV2/openTitle.ts).
 *
 * The scan takes one out this way too. What viewers have of it stays: progress, watched marks, My List.
 * An open is one answer about one title and can be wrong. If the title is there after all, the catch-up
 * scan lists it again (the portal then counts one more than the list), enrichment gives it its row back,
 * and everything a viewer had is on it. If it is gone, the sweep below ends its progress.
 *
 * `category`: where it was looked up; the row's own category's list is cleaned too. A title of
 * another profile is never touched. `notFrom`: this category's list is not looked at, for whoever calls takes
 * the title out of it (the front door's scan, infra/listCalls.ts).
 */
export async function hideTitle(contentId: string, category?: string, notFrom?: string): Promise<void> {
  if (titlesByRust()) {
    // Its row, its lists and what viewers have of it are looked after there.
    if (!(await askTitles("hide", { id: contentId, category: category ?? "*", slot: activeSlot() }))) throw new Error(`${contentId} is not hidden`);
    return;
  }
  if (ofOtherProfile(rawIdOf(contentId), activeSlot())) return;
  const ownRow = (await ContentMeta.findByPk(contentId, { attributes: ["portalCategoryId"], raw: true })) as any;
  const own = ownRow?.portalCategoryId;
  if (await UserProgress.count({ where: { mediaId: contentId } })) {
    const known = [own, category].find((c) => c && c !== "*") ?? "*";
    // A title that was stored (it was back) starts its week again; one hidden all along keeps its first `at`.
    await changeHidden((hidden) => { if (ownRow || !hidden[contentId]) hidden[contentId] = { category: String(known), at: Date.now() }; });
  }
  // Before the row goes, and once more when the lists are without it.
  await noteHiddenAt(contentId, Date.now() + (notFrom ? SCAN_WRITES_MS : 0));
  await removeTitle(contentId, category, notFrom);
  if (!notFrom) await noteHiddenAt(contentId, Date.now());
}

/** The one place where a title's progress ends without its viewer asking for it (sweepHiddenProgress). */
async function endProgress(contentId: string): Promise<void> {
  try {
    const deleted = await deleteProgressForMedia(contentId);
    if (deleted > 0) logger.info(`[MetaEnrich] Removed ${deleted} watch-progress row(s) of ${contentId}, which the provider has no more`);
  } catch (e: any) {
    logger.error(`[MetaEnrich] Failed to clean up UserProgress for ${contentId}: ${e.message}`);
  }
}

async function removeTitle(contentId: string, portalCategoryId?: string, notFrom?: string): Promise<void> {
  const existing = await ContentMeta.findByPk(contentId);
  if (!existing && !portalCategoryId) return;

  const groupKey = existing?.groupKey;
  const wasRepresentative = existing?.isRepresentative;
  const categories = new Set([portalCategoryId, existing?.portalCategoryId].filter((c): c is string => !!c));

  if (existing) {
    await keepTitle(existing.get({ plain: true })); // the admin's art locks and TMDB pin outlive the row
    await noteWas(existing);
    await removeAllTags(contentId);
    await existing.destroy();
  }

  if (notFrom) categories.delete(notFrom);
  if (listsByRust()) {
    if (categories.size) forgetLists(await askLists("hide", { id: contentId, categories: [...categories] }));
    categories.clear();
  }
  for (const category of categories) {
    const key = listKeyOf(contentId, category);
    const list = await xtreamCache.get<any[]>(key);
    if (Array.isArray(list) && listHas(contentId, list)) await xtreamCache.set(key, list.filter((item) => !listHas(contentId, [item])));
  }

  // This row was the one shown for its groupKey (e.g. "ABC") — if any other
  // language/format variant of the same title still exists, promote it so
  // the title doesn't just vanish from Discover if a still-valid variant
  // ("ABC Tamil") is sitting right there. Same tie-break preference as
  // recomputeRepresentatives() (tmdb-sourced > has a poster > most recently
  // enriched), just scoped to this one groupKey instead of a full-table scan.
  if (wasRepresentative && groupKey) {
    const siblings = (await ContentMeta.findAll({ where: { groupKey } })) as any[];
    if (siblings.length > 0) {
      const best = siblings.reduce((a: any, b: any) => {
        // As recomputeRepresentatives: TMDB 4, My Library 2, a poster 1; then the newest; then the smaller id.
        const score = (r: any) => (r.source === "tmdb" ? 4 : 0) + (r.portalCategoryId === LOCAL_CATEGORY ? 2 : 0) + (r.poster ? 1 : 0);
        const [sa, sb] = [score(a), score(b)];
        if (sa !== sb) return sa > sb ? a : b;
        const [ta, tb] = [new Date(a.enrichedAt).getTime() || 0, new Date(b.enrichedAt).getTime() || 0];
        if (ta !== tb) return ta > tb ? a : b;
        return String(a.id) < String(b.id) ? a : b;
      });
      await best.update({ isRepresentative: true });
      await markTagsRepresentative(best.id);
    }
  }

  clearDiscoverCache();
  logger.info(`[MetaEnrich] Pruned stale content ${contentId} (no longer present on portal)`);
}

// warmVodCache/warmSeriesCache (services/xtreamCache.ts) use fetchUntilKnown,
// which stops paginating the instant it hits an already-cached item — cheap
// (usually just page 1), but purely additive: it can only ever discover NEW
// items, never notice one that's disappeared from the provider. Otherwise-
// orphaned content only ever got cleaned up reactively, one item at a time,
// when a user happened to click something the portal had since 404'd on
// (hideTitle) — anything nobody clicked again just sat there forever.
//
// catchupScan() (services/xtreamCache.ts) already solves the detection side
// efficiently — it compares the portal's own reported total_items against
// the local count per category, doing a cheap bounded incremental scan when
// the portal has more, and only paying for a full-page scan when the total
// actually dropped (i.e. something was genuinely removed). It's normally
// manual-trigger-only (POST /api/v2/catchup-scan) and scans every category.
// This wraps it instead of reimplementing detection: passes `onRemoved` so
// every id catchupScan misses is also hidden here (ContentMeta + tags +
// list-cache; its progress only by sweepHiddenProgress — catchupScan itself only touches the
// list-cache), and scopes it to a small rotating slice of categories
// (SWEEP_CATEGORIES_PER_RUN) via `genreIds` so a full pass over the whole
// catalog completes gradually over many days/weeks — with a `throttleMs`
// pace on top — rather than a full-catalog re-fetch on every run. Content
// removal isn't time-sensitive the way new content is, so a slow rolling
// sweep is the right tradeoff.
const SWEEP_CATEGORIES_PER_RUN = 5;
const SWEEP_CURSOR_KEY = "content_sweep_cursor";

export async function sweepStaleContent(): Promise<void> {
  if (listsByRust()) return; // the front door compares, and says what is gone (infra/listCalls.ts)
  const movieGenres = await readGenres("movie");
  const seriesGenres = await readGenres("series");
  const genreIds = new Set<string>();
  for (const g of [...movieGenres, ...seriesGenres]) {
    if (g.id && g.id !== "*") genreIds.add(g.id);
  }
  const allIds = Array.from(genreIds).sort();
  if (allIds.length === 0) return;

  const cursorRow = await SystemConfig.findByPk(SWEEP_CURSOR_KEY);
  const startIdx = (Number(cursorRow?.value) || 0) % allIds.length;
  const sliceSize = Math.min(SWEEP_CATEGORIES_PER_RUN, allIds.length);
  const slice = Array.from({ length: sliceSize }, (_, i) => allIds[(startIdx + i) % allIds.length]);

  // Those in doubt are looked at again the next day, not after a whole round (services/listDoubts.ts), 20 at most.
  const inDoubt = new Set((await doubtedLists()).map((key) => key.replace(/^(vod_streams|series_list)_/, "")));
  const doubted = allIds.filter((id) => inDoubt.has(id) && !slice.includes(id)).slice(0, 20);

  let prunedCount = 0;
  const didRun = await catchupScan({
    genreIds: [...slice, ...doubted],
    throttleMs: THROTTLE_MS,
    onRemoved: async (contentId, categoryId) => {
      await hideTitle(contentId, categoryId);
      prunedCount++;
    },
  });

  if (!didRun) {
    // Another catchupScan (manual /api/v2/catchup-scan or an overlapping
    // previous sweep) was already in progress — this slice was never
    // actually checked. Don't advance the cursor, or these categories would
    // get silently skipped for a full rotation cycle instead of just retried
    // on the next run.
    logger.info(`[ContentSweep] Skipped — another catchup scan was already in progress. Will retry the same ${slice.length} categor${slice.length === 1 ? "y" : "ies"} next run.`);
    return;
  }

  await sweepHiddenProgress(new Set(slice), new Set(allIds)).catch((e) => logger.error(`[ContentSweep] hidden titles: ${e?.message ?? e}`));
  await SystemConfig.upsert({ key: SWEEP_CURSOR_KEY, value: (startIdx + sliceSize) % allIds.length });
  logger.info(`[ContentSweep] Checked ${slice.length} categor${slice.length === 1 ? "y" : "ies"} via catchupScan, pruned ${prunedCount} removed item(s).`);
}

/**
 * The titles hidden by an open or by the scan, in the categories that were just compared. The scan alone
 * cannot tell: one an open has hidden is no longer in the list it compares, and one missing from a
 * category may have moved to another. One that is listed again keeps its progress. For one that is not, the provider is asked once more, in every category; only an
 * empty list ends its progress. Without an answer it waits for the category's next turn.
 */
/** How long a hidden title keeps what viewers have of it, whatever the provider says meanwhile. */
const KEEP_HIDDEN_MS = 7 * 24 * 60 * 60 * 1000;

export async function sweepHiddenProgress(compared: Set<string>, categories: Set<string>, now = Date.now()): Promise<void> {
  refuseTitleWrite("hidden titles");
  const hidden = ((await SystemConfig.findByPk(HIDDEN_KEY))?.value ?? {}) as unknown as HiddenTitles;
  const native = await isNativeSeriesSource();
  for (const [contentId, { category, at }] of Object.entries(hidden)) {
    const slot = activeSlot();
    if (ofOtherProfile(rawIdOf(contentId), slot)) continue;
    // One whose category is not known, or is no more, is looked at every time.
    if (categories.has(category) && !compared.has(category)) continue;
    const list = await xtreamCache.get<any[]>(listKeyOf(contentId, category));
    let isBack = (Array.isArray(list) && listHas(contentId, list)) || !!(await ContentMeta.findByPk(contentId, { attributes: ["id"], raw: true }));
    if (!isBack) {
      if (now - at < KEEP_HIDDEN_MS) continue;
      const ask = { category: "*", page: 1, movieId: rawIdOf(contentId) as any };
      const provider = serverManager.getProvider();
      const answer = await inBackground(() => (native && contentId.startsWith("series_") ? provider.getSeries(ask) : provider.getMovies(ask))).catch(() => null);
      const titles = answer?.js?.data;
      if (!Array.isArray(titles) || slot !== activeSlot() || slot !== serverManager.providerSlot()) continue;
      isBack = titles.length > 0;
      // Certain only when the provider says so itself: an empty list and a total_items that is present and 0.
      const total = answer?.js?.total_items;
      if (!isBack && !(total !== undefined && total !== null && Number(total) === 0)) continue;
      if (!isBack) await endProgress(contentId);
    }
    await changeHidden((h) => { delete h[contentId]; });
  }
}

let isEnriching = false;

// backfillBackdrops has no way to distinguish "not tried yet" from "tried,
// TMDB has no backdrop" — both leave backdropHd null — so it would re-fetch
// the same permanently-backdrop-less rows from TMDB on every automatic run
// forever. Keep it out of the automatic startup/24h path; only run it when
// explicitly requested (manual admin trigger).
// ---- one-time catalog fix-ups, by generation --------------------------------------------
// Each generation runs once per database (SystemConfig remembers the last one done), after
// the regular enrichment pass, so a server upgrade repairs existing rows without a manual
// re-enrichment of the whole catalog.
const FIXUP_KEY = "meta_fixup_generation";
const FIXUP_GENERATION = 3;

// Each step is remembered on its own as soon as it finishes (a restart mid-way never
// repeats a finished step). The regroup is cheap and runs first, with representatives and
// the Discover index refreshed right after, so a bad grouping left in the database (the
// TMDB-id-only regroup of 2026-10-20 hid ~8,000 titles) is repaired within minutes of
// startup instead of after the slow TMDB passes.
const FIXUP_STEPS_KEY = "meta_fixup_steps";

async function runFixups(): Promise<void> {
  const legacy = Number((await SystemConfig.findByPk(FIXUP_KEY))?.value ?? 0);
  const row = await SystemConfig.findByPk(FIXUP_STEPS_KEY);
  const done = new Set<string>(Array.isArray(row?.value) ? row!.value : []);
  // Servers that recorded the earlier single generation number: keep what it had finished.
  if (legacy >= 1) done.add("retry-unmatched");
  if (legacy >= 2) done.add("reclean-channels");
  if (legacy >= 3) done.add("regroup-v1");
  // A step that returns false was not finished (TMDB gave no answer for some titles): it is not
  // marked done and runs again next time; the steps after it still run.
  const step = async (name: string, run: () => Promise<void | false>) => {
    if (done.has(name)) return;
    logger.info(`[MetaEnrich] fix-up step: ${name}`);
    if ((await run()) === false) { logger.warn(`[MetaEnrich] fix-up step ${name} not finished (TMDB gave no answer for some titles); it runs again next time`); return; }
    done.add(name);
    await SystemConfig.upsert({ key: FIXUP_STEPS_KEY, value: [...done] });
  };
  await step("regroup-v1", async () => {
    await regroupAll();
    await recomputeRepresentatives();
    clearDiscoverCache();
  });
  // "- Turkish" / "Turkish Drama :" became tags (titleClean.ts): regroup and rename those.
  await step("regroup-turkish", async () => {
    await regroupAll(/turkish/i);
    await recomputeRepresentatives();
    clearDiscoverCache();
  });
  // Streaming-service prefixes ("Zee5 Originals : X", "Sony Liv : X", "Hotstar : X") joined
  // the channel list: re-clean and regroup those few rows.
  await step("reclean-services", async () => {
    await regroupAll(/zee\s?5|sony\s?liv|hotstar|jio\s?cinema|voot|^\s*aha\s*:/i);
    await recomputeRepresentatives();
    clearDiscoverCache();
  });
  // More channels and their longer spellings (Surya TV, Flowers TV, "Star Suvarna Kannada",
  // "Hum Tv Drama", ...) and the label prefixes ("Urdu Tv Show :", "Web Series :"): every row
  // with a channel is re-cleaned by regroupAll; the labels are named here.
  await step("reclean-channels-2", async () => {
    await regroupAll(/^\s*(urdu\s+tv|urdu\s+show|web\s+series)\s*:/i);
    await recomputeRepresentatives();
    clearDiscoverCache();
  });
  // Short language codes count as tags only where marked ("Title - Ben", "Title (Tam)"), no
  // longer inside titles ("Ben 10", "En Kadhale", "La Vie en Rose"; titleClean.ts): the cleaned
  // names that grew back and their groups are rewritten (about 200 rows on one catalog).
  await step("reclean-short-codes", async () => {
    await regroupAll();
    await recomputeRepresentatives();
    clearDiscoverCache();
  });
  // Season parts of one show ("Lost: Season 2") share its group (content/seasonParts.ts):
  // wrongly matched or unmatched parts are matched to their show, then every group is rebuilt.
  await step("season-parts-match", async () => { logger.info(`[MetaEnrich] ${await matchSeasonParts()}`); });
  await step("regroup-seasons", async () => {
    await regroupAll();
    await recomputeRepresentatives();
    clearDiscoverCache();
  });
  // Keys no longer depend on dashes, apostrophes and "!?.," (foldKeyPunctuation): copies of
  // one title spelled differently become one title with versions.
  await step("regroup-punctuation", async () => {
    await regroupAll();
    await recomputeRepresentatives();
    clearDiscoverCache();
  });
  // One-word names TMDB gave a longer title they are only a word of ("VS" -> Coyote vs. Acme).
  await step("rematch-one-word-names", async () => {
    logger.info(`[MetaEnrich] ${await rematchOneWordNames()}`);
    await regroupAll();
    await recomputeRepresentatives();
    clearDiscoverCache();
  });
  // The first run read only object-shaped meta (stored meta is JSON text), the second knew only some
  // players' names before a link.
  await step("seal-progress-links", async () => {});
  await step("seal-progress-links-2", async () => {});
  await step("seal-progress-links-3", sealProgressLinks);
  await step("backfill-credits", backfillCreditsAndOverview);
  await step("fix-year-mismatches", fixYearMismatches);
  await step("backfill-ratings-creators", backfillRatingsAndCreators);
  await step("backfill-details", backfillDetails);
  // Second pass: titles the first pass lost to "database is locked" (before writes retried).
  await step("backfill-details-2", backfillDetails);
  await step("retry-unmatched", retryUnmatched);
  await step("reclean-channels", recleanChannelNames);
  // The TMDB passes write rows through upsertContent (groupKeyFor), so their groups are
  // already right; recomputeRepresentatives at the end of enrichContentMeta picks again.
}

/**
 * Titles whose own year ("Wonder Woman 1973") is more than a year from the year of the TMDB
 * entry they were matched to (316 on the live catalog, 2026-10-20): searched again with the
 * year rule (tmdb.ts pickResult). They get the right entry or, failing that, the portal's own
 * poster, genres and plot, with the wrong cast/description cleared.
 */
export async function fixYearMismatches(): Promise<void | false> {
  const rows = (await ContentMeta.findAll({
    where: { tmdbId: { [Op.ne]: null }, tmdbIdLocked: null }, // not titles an admin matched by hand
    attributes: ["id", "type", "name", "year", "portalCategoryId"],
    raw: true,
  })) as any[];
  const suspect = rows.filter((r) => {
    const ty = titleYearOf(r.name);
    return ty !== null && /^\d{4}$/.test(String(r.year || "")) && Math.abs(Number(r.year) - ty) > 1;
  });
  if (suspect.length === 0) return;
  // The portal's own data for the fallback (the stored poster/genres are the wrong title's).
  const portal = new Map<string, any>();
  for (const [kind, prefix, idKey] of [["movie", "vod_streams_", "stream_id"], ["series", "series_list_", "series_id"]] as const) {
    const genres = await readGenres(kind === "movie" ? "movie" : "series");
    for (const g of genres) {
      if (!g.id || g.id === "*") continue;
      for (const item of (await xtreamCache.get<any[]>(`${prefix}${g.id}`)) ?? []) portal.set(`${kind}_${item[idKey]}`, item);
    }
  }
  // The match stands when the portal's own year field agrees with TMDB: then the number in
  // the name is what is off (part of the title, an upload year...) — 212 of 313 on the live
  // catalog, e.g. "Streisand: Live in Concert 2006" (portal and TMDB: 2009). Only titles
  // whose name AND portal year both disagree ("Karz 2002" matched to the 1980 Karz) are
  // searched again.
  const portalYear = (item: any): number | null => {
    const m = /(?:19|20)\d{2}/.exec(String(item?.year ?? item?.releaseDate ?? item?.releasedate ?? ""));
    return m ? Number(m[0]) : null;
  };
  const wrong = suspect.filter((r) => {
    const py = portalYear(portal.get(r.id));
    return py === null || Math.abs(py - Number(r.year)) > 1;
  });
  let rematched = 0, cleared = 0, open = 0, noEntry = 0;
  const ask = new AskState("year fix");
  for (const row of wrong) {
    if (ask.stopped) break;
    const kind = row.type === "movie" ? "movie" : "tv";
    const portalId = String(row.id).replace(/^(movie|series)_/, "");
    const cacheKey = kind === "movie" ? `tmdb_movie_${portalId}` : `tmdb_tv_${portalId}`;
    const item = portal.get(row.id);
    // Without the provider's list entry there is nothing to compare or fall back to: the title is left, the step stays open.
    if (!item) { noEntry++; continue; }
    try {
      const kept = await xtreamCache.get<any>(cacheKey);
      await xtreamCache.delete(cacheKey);
      const resolved = await resolveMeta(
        kind,
        cacheKey,
        row.name,
        String(titleYearOf(row.name) ?? ""),
        splitList(item?.genres_str ?? item?.genre),
        splitList(item?.country),
        item?.stream_icon || item?.cover || null,
        portalPlot(item),
        undefined,
        ask,
      );
      if (resolved.unanswered) { open++; if (kept !== undefined) await xtreamCache.set(cacheKey, kept); continue; } // no answer: the title keeps the match and the kept answer
      if (resolved.tmdbId) rematched++; else cleared++;
      await upsertContent(row.id, row.type, row.name, resolved, row.portalCategoryId || "", "row");
    } catch (e: any) {
      logger.error(`[MetaEnrich] year fix ${row.name}: ${e.message}`);
    }
  }
  logger.info(`[MetaEnrich] year mismatches: ${suspect.length} found, ${suspect.length - wrong.length} kept (portal year agrees with TMDB), ${wrong.length} re-checked: ${rematched} matched the right entry, ${cleared} back to portal data`);
  if (ask.stopped || noEntry > 0 || tooManyOpen(open, wrong.length)) return false;
}

/**
 * Watch-progress records that stored a raw upstream stream link (23 on the live server,
 * 2026-10-20: CDN links a browser had received for an episode): sealed in place, so
 * resuming still works and nothing readable is left (infra/sealedCmd.ts).
 */

/**
 * Ratings and IMDb ids were not stored, and series had no creators (only a "Director" credit was read,
 * which a series rarely has: 16% of series had one, 2026-10-20). Every TMDB-matched row
 * without a rating (or a series without creators) has its TMDB details fetched again by its
 * id; only the rating, creators, and empty cast / overview are written. About 100k rows, a few
 * hours in the background; a restart resumes with the rows still missing.
 */
async function backfillRatingsAndCreators(): Promise<void> {
  const rows = (await ContentMeta.findAll({
    where: { tmdbId: { [Op.ne]: null } },
    attributes: ["id", "type", "tmdbId", "cast", "director", "overview", "rating", "imdbId", "year", "isRepresentative", "ratingsCheckedAt"],
    raw: true,
  })) as any[];
  // Newest titles first (what people open first), the card shown in Discover before its
  // other versions. A title TMDB already answered for (ratingsCheckedAt) is not asked again
  // after a restart, even when TMDB had no rating or IMDb id for it.
  const todo = rows
    .filter((r) => !r.ratingsCheckedAt && (r.rating == null || !r.imdbId || (r.type === "series" && !r.director)))
    .sort((a, b) => (Number(b.year) || 0) - (Number(a.year) || 0) || Number(!!b.isRepresentative) - Number(!!a.isRepresentative));
  let filled = 0;
  for (let i = 0; i < todo.length; i++) {
    const r = todo[i];
    try {
      const meta = await fetchMetaByTmdbId(r.type === "series" ? "tv" : "movie", Number(r.tmdbId));
      if (meta) {
        // Recorded only when TMDB answered: a failed request is tried again next run.
        const patch: Record<string, string | number | Date> = { ratingsCheckedAt: new Date() };
        if (meta.rating != null) { patch.rating = meta.rating; patch.ratingCount = meta.ratingCount ?? 0; }
        if (meta.imdbId) patch.imdbId = meta.imdbId;
        if (r.type === "series" && !r.director && meta.director) patch.director = meta.director;
        if (!r.cast && meta.cast) patch.cast = meta.cast;
        if (!r.overview && meta.overview) patch.overview = meta.overview;
        if (Object.keys(patch).length > 1) filled++;
        await ContentMeta.update(patch, { where: { id: r.id } });
      }
    } catch (e: any) {
      logger.error(`[MetaEnrich] creators ${r.id}: ${e.message}`);
    }
    // TMDB allows ~40 requests/s; 8/s leaves room for the app's own lookups.
    await sleep(120);
    if ((i + 1) % 2000 === 0) logger.info(`[MetaEnrich] ratings/creators: ${i + 1}/${todo.length} checked, ${filled} filled`);
  }
  logger.info(`[MetaEnrich] ratings/creators: ${filled} of ${todo.length} titles filled in`);
}

/**
 * Series TMDB does not know get a description, cast and creators from TVmaze when it has the
 * show under the exact same title (content/tvmaze.ts). Runs after every enrichment pass; a
 * series is looked up once (cache key tvmaze_series_<id>), and only empty fields are filled.
 */
async function enrichFromTvmaze(): Promise<void> {
  if (!setting<boolean>("tvmazeEnabled")) return;
  const rows = (await ContentMeta.findAll({
    where: { type: "series", tmdbId: null, isRepresentative: true },
    attributes: ["id", "name", "trimmedName", "year", "cast", "director", "overview", "poster", "rating"],
    raw: true,
  })) as any[];
  // Newest first, like the TMDB backfill.
  const todo = rows.filter((r) => !r.overview || !r.cast).sort((a, b) => (Number(b.year) || 0) - (Number(a.year) || 0));
  let looked = 0, matched = 0;
  for (const r of todo) {
    const key = `tvmaze_series_${r.id}`;
    if (await xtreamCache.get<any>(key)) continue;
    looked++;
    try {
      const show = await findTvmazeShow(stripReleaseNoise(r.name) || r.trimmedName || r.name, r.year, channelOf(r.name));
      await xtreamCache.set(key, show ? { id: show.id } : { _not_found: true });
      if (!show) continue;
      const patch: Record<string, string | number> = {};
      if (r.rating == null && show.rating != null) patch.rating = show.rating;
      if (!r.overview && show.summary) patch.overview = show.summary;
      if (!r.cast && show.cast) patch.cast = show.cast;
      if (!r.director && show.creators) patch.director = show.creators;
      if (!r.poster && show.poster) patch.poster = show.poster;
      if (Object.keys(patch).length) { await ContentMeta.update(patch, { where: { id: r.id } }); matched++; }
    } catch (e: any) {
      logger.error(`[TVmaze] ${r.name}: ${e.message}`);
    }
    if (looked % 500 === 0) logger.info(`[TVmaze] ${looked} looked up, ${matched} filled`);
  }
  if (looked) logger.info(`[TVmaze] done: ${looked} series looked up, ${matched} filled in (of ${todo.length} without description or cast)`);
}

/**
 * Rows saved before cast/director/overview were stored (July) never got them, though the
 * TMDB data cached on the server has them (55k casts, 63k descriptions measured on the live
 * catalog, 2026-10-20). Copied from that cache, nothing fetched; for titles TMDB does not
 * know, the description falls back to the portal's own plot. Only empty fields are filled.
 */
export async function backfillCreditsAndOverview(): Promise<void> {
  const rows = (await ContentMeta.findAll({
    attributes: ["id", "type", "tmdbId", "cast", "director", "overview"],
    raw: true,
  })) as any[];
  const needs = rows.filter((r) => !r.overview || (r.tmdbId && (!r.cast || !r.director)));
  // Portal plots for the unmatched ones, from the warmed category lists.
  const plots = new Map<string, string>();
  // A matched title may have no description at TMDB either.
  if (needs.some((r) => !r.overview)) {
    for (const [kind, prefix, idKey] of [["movie", "vod_streams_", "stream_id"], ["series", "series_list_", "series_id"]] as const) {
      const genres = await readGenres(kind === "movie" ? "movie" : "series");
      for (const g of genres) {
        if (!g.id || g.id === "*") continue;
        for (const item of (await xtreamCache.get<any[]>(`${prefix}${g.id}`)) ?? []) {
          const plot = portalPlot(item);
          if (plot) plots.set(`${kind}_${item[idKey]}`, plot);
        }
      }
    }
  }
  const BATCH = 500;
  let changed = 0;
  for (let i = 0; i < needs.length; i += BATCH) {
    const slice = needs.slice(i, i + BATCH);
    const cached = await xtreamCache.getMany<any>(
      slice.filter((r) => r.tmdbId).map((r) => `${r.type === "movie" ? "tmdb_movie_" : "tmdb_tv_"}${String(r.id).replace(/^(movie|series)_/, "")}`),
    );
    await ContentMeta.sequelize!.transaction(async (transaction) => {
      for (const r of slice) {
        const key = `${r.type === "movie" ? "tmdb_movie_" : "tmdb_tv_"}${String(r.id).replace(/^(movie|series)_/, "")}`;
        const meta = r.tmdbId ? cached.get(key) : undefined;
        const patch: Record<string, string> = {};
        if (!r.cast && meta?.cast) patch.cast = meta.cast;
        if (!r.director && meta?.director) patch.director = meta.director;
        const overview = (meta && !meta._not_found && meta.overview) || plots.get(r.id);
        if (!r.overview && overview) patch.overview = overview;
        if (Object.keys(patch).length === 0) continue;
        await ContentMeta.update(patch, { where: { id: r.id }, transaction });
        changed++;
      }
    });
  }
  logger.info(`[MetaEnrich] credits/descriptions filled in for ${changed} of ${needs.length} rows that lacked them`);
}

/**
 * Generation 3: every row's group and cleaned name recomputed with the current rules
 * (groupKeyFor, stripReleaseNoise), in batched transactions. Representatives are picked
 * again right after (enrichContentMeta), so Discover shows one card per real title.
 */
function regroupAll(alsoRename?: RegExp): Promise<void> {
  return inHeavyTurn("re-grouping all titles", () => regroupAllNow(alsoRename));
}

async function regroupAllNow(alsoRename?: RegExp): Promise<void> {
  const rows = (await ContentMeta.findAll({
    attributes: ["id", "type", "name", "year", "tmdbId", "groupKey", "trimmedName", "portalCategoryId"],
    raw: true,
  })) as any[];
  // The cleaned name is only rewritten where today's rules are meant to change it: a title
  // with a channel in front, or a name the old prefix pattern had cut short ("Wars" ->
  // "Star Wars"). Other rows keep theirs, so no older cleaning rule is applied anew.
  const changes = rows
    .map((r) => {
      const fresh = displayNameOf(r.type, r.name);
      const old = r.trimmedName || "";
      const seasonPart = r.type === "series" && !!seasonMarkerOf(r.name);
      const trimmedName = seasonPart || channelOf(r.name) || fresh.length > old.length || alsoRename?.test(r.name) ? fresh : old;
      return { id: r.id, groupKey: groupKeyFor(r.type, r.name, r.year, r.tmdbId, r.portalCategoryId), trimmedName, old: r };
    })
    .filter((c) => c.groupKey !== c.old.groupKey || c.trimmedName !== (c.old.trimmedName || ""));
  const BATCH = 500;
  for (let i = 0; i < changes.length; i += BATCH) {
    await ContentMeta.sequelize!.transaction(async (transaction) => {
      for (const c of changes.slice(i, i + BATCH)) {
        await ContentMeta.update({ groupKey: c.groupKey, trimmedName: c.trimmedName }, { where: { id: c.id }, transaction });
      }
    });
  }
  logger.info(`[MetaEnrich] regrouped: ${changes.length} of ${rows.length} rows got a new group or cleaned name`);
}

/**
 * A portal's word lists changed (Admin, content/titleWords.ts): titles holding one of [words]
 * get their cleaned name and group recomputed, every other row only its group when it moved.
 * One run at a time; words arriving meanwhile are merged into the next run.
 */
let recleanRunning = false;
const recleanPending = new Set<string>();
export function recleanForWords(words: string[]): void {
  if (titlesByRust()) {
    // It cleans with the words in the answer stamp: they go first.
    void import("@/infra/answerStamp")
      .then((stamp) => stamp.sendAnswerStampNow())
      .then(() => askTitles("reclean", { words }))
      .catch((e) => logger.error(`[MetaEnrich] the front door was not asked to clean titles again: ${e?.message ?? e}`));
    return;
  }
  for (const w of words) if (w.trim()) recleanPending.add(w.trim().toLowerCase());
  if (recleanRunning || !recleanPending.size) return;
  recleanRunning = true;
  void (async () => {
    try {
      while (recleanPending.size) {
        const batch = [...recleanPending];
        recleanPending.clear();
        const escaped = batch.map((w) => w.replace(/[.*+?^${}()|[\]\\]/g, "\\$&").replace(/ /g, "\\s+"));
        logger.info(`[MetaEnrich] title words changed (${batch.length}): re-cleaning`);
        await regroupAll(new RegExp(`\\b(?:${escaped.join("|")})\\b`, "i"));
        await recomputeRepresentatives();
        clearDiscoverCache();
      }
    } catch (e: any) {
      logger.error(`[MetaEnrich] re-clean after title word changes failed: ${e?.message ?? e}`);
    } finally {
      recleanRunning = false;
    }
  })();
}

/**
 * Titles TMDB never matched, tried against IMDb (job "imdb-unmatched", when IMDb matching is
 * on; content/imdbIndex.ts): [limit] rows per run in id order from where the last run stopped,
 * from the start again after each new index. TMDB is asked only for the ones IMDb found.
 */
/** A content row's item in the portal's cached category list (its director, cast, year...). */
async function portalListItem(cache: Map<string, Map<string, any>>, row: { id: string; type: string; portalCategoryId?: string | null }): Promise<any | undefined> {
  const key = row.type === "series" ? `series_list_${row.portalCategoryId}` : `vod_streams_${row.portalCategoryId}`;
  let byId = cache.get(key);
  if (!byId) {
    const list = (await xtreamCache.get<any[]>(key)) ?? [];
    byId = new Map(list.map((it) => [String(row.type === "series" ? it.series_id : it.stream_id), it]));
    cache.set(key, byId);
  }
  return byId.get(String(row.id).replace(/^(movie|series)_/, ""));
}

/**
 * Admin "Fix match" for a portal title: matched to [tmdbId] now and locked (tmdbIdLocked), so
 * no job matches it again; null forgets the choice and matches it automatically, as when it
 * was new. Every version of the title goes with it (the rows of its group, as the apps show them
 * under one card: "The Moon" Tamil, Telugu and Hindi dub were all matched to Killers of the
 * Flower Moon, owner 2026-10-23). null when there is no such portal title; throws when TMDB does
 * not know the id.
 */
/** Which season parts matchSeasonParts moves to which TMDB title (pure; see there). */
export function planSeasonPartMatches(rows: any[], catLang: Map<string, string>): { row: any; tmdbId: number }[] {
  const langOf = (r: any) => catLang.get(String(r.portalCategoryId)) ?? "";
  const byBase = new Map<string, any[]>();
  for (const r of rows) {
    const base = seriesBaseKey(r.name);
    const list = byBase.get(base) ?? [];
    list.push(r);
    byBase.set(base, list);
  }
  const named = (r: any, base: string) => !!r.tmdbId && !!r.originalTitle && normalizeTitleKey(r.originalTitle) === base;
  const moves: { row: any; tmdbId: number }[] = [];
  for (const [base, list] of byBase) {
    if (list.length < 2 || !list.some((r) => seasonMarkerOf(r.name))) continue;
    for (const part of list) {
      if (!seasonMarkerOf(part.name) || part.tmdbIdLocked || named(part, base)) continue;
      const lang = langOf(part);
      const votes = new Map<number, number>();
      for (const r of list) if (r !== part && named(r, base) && langOf(r) === lang) votes.set(r.tmdbId, (votes.get(r.tmdbId) ?? 0) + 1);
      const ranked = [...votes].sort((a, b) => b[1] - a[1]);
      if (ranked.length === 0 || (ranked.length > 1 && ranked[0][1] === ranked[1][1])) continue;
      if (Number(part.tmdbId) === ranked[0][0]) continue;
      // A match most of the show's parts share is not overruled by fewer: a TMDB title in
      // another script ("बिग बॉस" for Bigg Boss) is not "named like the show", yet right.
      const current = part.tmdbId ? list.filter((r) => r.tmdbId === part.tmdbId && langOf(r) === lang).length : 0;
      if (current >= ranked[0][1]) continue;
      moves.push({ row: part, tmdbId: ranked[0][0] });
    }
  }
  return moves;
}

/**
 * Season parts of one show matched to different TMDB titles, or to none (content/seasonParts.ts):
 * "Lost: Season 1" matched to Attack on Titan while Seasons 3-6 are Lost, "Asianet : Mylanchi
 * S07" unmatched beside a matched "Mylanchi Season 7". Such a part is matched to its show, so
 * it joins the show's group, when all of this holds:
 * - its own match is missing or plainly not this show (the TMDB title is not the show's name);
 * - exactly one TMDB title named like the show is used by its other parts (or one most of them
 *   use), in a category of the same language as the part's;
 * - more of its parts use that title than use the part's own match;
 * - nobody fixed the part's match by hand (Admin's Fix match locks it).
 * Two real shows of the same name (Empire 1962 and Empire 2015) are left as they are.
 */
export async function matchSeasonParts(): Promise<string> {
  const rows = (await ContentMeta.findAll({
    where: { type: "series", portalCategoryId: { [Op.ne]: LOCAL_CATEGORY } },
    attributes: ["id", "type", "name", "poster", "tmdbId", "originalTitle", "portalCategoryId", "tmdbIdLocked", "groupKey"],
    raw: true,
  })) as any[];
  const catLang = new Map<string, string>();
  for (const t of ["series", "movie"] as const) {
    for (const g of await readGenres(t)) {
      const l = languageOfCategory(g.title);
      if (l && !catLang.has(String(g.id))) catLang.set(String(g.id), l);
    }
  }
  const moves = planSeasonPartMatches(rows, catLang);
  const metas = new Map<number, TmdbMeta | null>();
  const lists = new Map<string, Map<string, any>>();
  let done = 0;
  for (const m of moves) {
    if (!metas.has(m.tmdbId)) {
      metas.set(m.tmdbId, await fetchMetaByTmdbId("tv", m.tmdbId).catch(() => null));
      await sleep(THROTTLE_MS);
    }
    const meta = metas.get(m.tmdbId);
    if (!meta) continue;
    try {
      await applyMatch(m.row, "tv", meta, m.tmdbId, lists);
      done++;
      logger.info(`[MetaEnrich] season part "${m.row.name}" matched to its show (TMDB ${m.tmdbId}, was ${m.row.tmdbId ?? "none"})`);
    } catch (e: any) {
      logger.warn(`[MetaEnrich] season part "${m.row.name}" not re-matched: ${e?.message ?? e}`);
    }
  }
  if (done) {
    await withBusyRetry("[MetaEnrich] updating Discover", () => recomputeRepresentatives());
    clearDiscoverCache();
  }
  return `${done} of ${moves.length} season parts matched to their show`;
}

/** One portal row matched to [meta] (null: matched automatically again), locked to [lockId]. */
async function applyMatch(v: any, kind: "movie" | "tv", meta: TmdbMeta | null, lockId: number | null, lists: Map<string, Map<string, any>>): Promise<number | null> {
  const portalId = String(v.id).replace(/^(movie|series)_/, "");
  const cacheKey = kind === "movie" ? `tmdb_movie_${portalId}` : `tmdb_tv_${portalId}`;
  if (meta) await xtreamCache.set(cacheKey, meta);
  else await xtreamCache.delete(cacheKey);
  const it = await portalListItem(lists, v).catch(() => undefined);
  const resolved = await resolveMeta(
    kind, cacheKey, v.name, extractYear(it?.year || it?.releaseDate || it?.added || ""),
    splitList(it?.genres_str ?? it?.genre), splitList(it?.country),
    it?.stream_icon || it?.cover || v.poster || null, portalPlot(it),
    { directors: it?.director, cast: it?.actors || it?.cast, imdbRating: it?.rating_imdb },
  );
  // TMDB could not be asked: the match stays as it was (an error to the admin, not a "none").
  if (resolved.unanswered) throw new Error("TMDB does not answer; the match is unchanged, try again later");
  await withBusyRetry(`[MetaEnrich] fix match ${v.name}`, async () => {
    await upsertContent(v.id, v.type, v.name, resolved, v.portalCategoryId || "", "row", true);
    await ContentMeta.update({ tmdbIdLocked: lockId ?? null }, { where: { id: v.id } });
  });
  return resolved.tmdbId ?? null;
}

/**
 * A one-word name matched to a longer title it is only a middle word of ("VS" -> "Coyote vs.
 * Acme", "Golden" -> "Kingsman: The Golden Circle"): the TMDB pick before oneWordFits
 * (content/tmdb.ts). Pure; [rows] carry trimmedName and originalTitle. Titles named in
 * another script are left alone (no English title is stored to compare with).
 */
export function oneWordMismatches<T extends { trimmedName?: string | null; originalTitle?: string | null; tmdbIdLocked?: number | null }>(rows: T[]): T[] {
  const norm = (s: string) => s.toLowerCase().replace(/[^\p{L}\p{N}]+/gu, " ").trim();
  return rows.filter((r) => {
    if (r.tmdbIdLocked || !r.trimmedName || !r.originalTitle || !/^[\u0000-ɏ\s]+$/.test(r.originalTitle)) return false;
    const want = norm(r.trimmedName);
    const words = norm(r.originalTitle).split(" ");
    return !!want && !want.includes(" ") && words.length >= 3 && words[0] !== want && words.slice(1).includes(want);
  });
}


/** A title the admin cannot merge (unknown, other type, a loop): the message says why. */
export class MergeRefused extends Error {}

const MERGE_ATTRS = ["id", "type", "name", "year", "tmdbId", "groupKey", "portalCategoryId", "trimmedName"];

/** Rows of [type] in [keys] whose group changes under the current merges, moved to it. */
async function regroupKeys(type: string, keys: string[]): Promise<number> {
  const rows = (await ContentMeta.findAll({ where: { type, groupKey: [...new Set(keys)] }, attributes: MERGE_ATTRS, raw: true })) as any[];
  let moved = 0;
  await ContentMeta.sequelize!.transaction(async (transaction) => {
    for (const r of rows) {
      const key = groupKeyFor(r.type, r.name, r.year, r.tmdbId, r.portalCategoryId);
      if (key === r.groupKey) continue;
      await ContentMeta.update({ groupKey: key }, { where: { id: r.id }, transaction });
      moved++;
    }
  });
  return moved;
}

/**
 * Admin "Merge with…" (title page): every copy of [fromId]'s title joins [intoId]'s title as
 * versions (owner 2026-11-05: "Dune: Part One" from the NAS beside the portal's "Dune"). Kept by
 * content/titleMerges.ts; new copies of the merged title follow.
 */
export async function mergeTitles(fromId: string, intoId: string): Promise<{ from: string; to: string; moved: number }> {
  const a = (await ContentMeta.findByPk(fromId, { attributes: MERGE_ATTRS, raw: true })) as any;
  const b = (await ContentMeta.findByPk(intoId, { attributes: MERGE_ATTRS, raw: true })) as any;
  if (!a || !b) throw new MergeRefused("Unknown title");
  if (a.type !== b.type) throw new MergeRefused("A movie can only be merged with a movie, a show with a show");
  const from = naturalGroupKeyFor(a.type, a.name, a.year, a.tmdbId, a.portalCategoryId);
  const to = b.groupKey || groupKeyFor(b.type, b.name, b.year, b.tmdbId, b.portalCategoryId);
  const problem = mergeProblem(from, to);
  if (problem) throw new MergeRefused(problem);
  const before = a.groupKey || from;
  await addTitleMerge({ type: a.type, from, to, fromName: a.trimmedName || a.name, toName: b.trimmedName || b.name });
  const moved = await withBusyRetry("[MetaEnrich] merging titles", () => regroupKeys(a.type, [from, before]));
  await withBusyRetry("[MetaEnrich] updating Discover", () => recomputeRepresentatives());
  clearDiscoverCache();
  logger.info(`[MetaEnrich] merged "${a.trimmedName || a.name}" into "${b.trimmedName || b.name}" (${moved} copies)`);
  return { from, to: mergedKey(from), moved };
}

/** Undoes the merge of group [from]: its copies form their own title again. */
export async function unmergeTitle(from: string): Promise<{ moved: number } | null> {
  const merge = listTitleMerges().find((m) => m.from === from);
  if (!merge) return null;
  const target = merge.to;
  await removeTitleMerge(from);
  const moved = await withBusyRetry("[MetaEnrich] undoing a merge", () => regroupKeys(merge.type, [target]));
  await withBusyRetry("[MetaEnrich] updating Discover", () => recomputeRepresentatives());
  clearDiscoverCache();
  logger.info(`[MetaEnrich] merge of "${merge.fromName}" into "${merge.toName}" undone (${moved} copies)`);
  return { moved };
}

/**
 * Those titles are searched again with today's rules: the same title is kept, another one is
 * taken, and none leaves the title unmatched with the portal's own poster and plot. Nothing
 * is changed while TMDB does not answer (a failed search reads as no result).
 */
async function rematchOneWordNames(): Promise<string> {
  const rows = oneWordMismatches((await ContentMeta.findAll({
    where: { tmdbId: { [Op.ne]: null }, portalCategoryId: { [Op.ne]: LOCAL_CATEGORY } },
    attributes: ["id", "type", "name", "year", "poster", "portalCategoryId", "trimmedName", "originalTitle", "tmdbId", "tmdbIdLocked"],
    raw: true,
  })) as any[]);
  if (!rows.length) return "no one-word names to match again";
  if (!(await tmdbReachable())) throw new Error("TMDB does not answer; trying again on the next start");
  const lists = new Map<string, Map<string, any>>();
  let kept = 0, moved = 0, cleared = 0;
  for (const row of rows) {
    const kind = row.type === "movie" ? "movie" : "tv";
    const got = kind === "movie" ? await lookupMovie(row.name, row.year || undefined) : await lookupTV(row.name, row.year || undefined);
    await sleep(THROTTLE_MS);
    if (got.state === "unanswered") throw new Error("TMDB stopped answering; trying again on the next start");
    const meta = got.state === "found" ? got.value : null;
    if (meta && Number(meta.tmdbId) === Number(row.tmdbId)) { kept++; continue; }
    // An admin may have pinned the title while TMDB was being asked: the pin is read again.
    if (((await ContentMeta.findByPk(row.id, { attributes: ["tmdbIdLocked"], raw: true })) as any)?.tmdbIdLocked) continue;
    if (meta) {
      await applyMatch(row, kind, meta, null, lists);
      moved++;
    } else {
      const portalId = String(row.id).replace(/^(movie|series)_/, "");
      await xtreamCache.set(kind === "movie" ? `tmdb_movie_${portalId}` : `tmdb_tv_${portalId}`, { _not_found: true });
      await applyMatch(row, kind, null, null, lists);
      await withBusyRetry(`[MetaEnrich] unmatch ${row.name}`, () => ContentMeta.update({ tmdbId: null }, { where: { id: row.id } }));
      cleared++;
    }
    logger.info(`[MetaEnrich] one-word name ${row.name}: was ${row.originalTitle}, now ${meta ? meta.tmdbId : "unmatched"}`);
  }
  return `one-word names matched again: ${rows.length} (${kept} kept, ${moved} to another title, ${cleared} unmatched)`;
}

export async function fixPortalMatch(contentId: string, tmdbId: number | null): Promise<{ tmdbId: number | null; locked: boolean; versions: number } | null> {
  const attributes = ["id", "type", "name", "poster", "portalCategoryId", "groupKey"];
  const row = (await ContentMeta.findByPk(contentId, { attributes, raw: true })) as any;
  if (!row || row.portalCategoryId === LOCAL_CATEGORY) return null;
  const versions = row.groupKey
    ? ((await ContentMeta.findAll({ where: { groupKey: row.groupKey, type: row.type, portalCategoryId: { [Op.ne]: LOCAL_CATEGORY } }, attributes, raw: true })) as any[])
    : [row];
  const kind = row.type === "movie" ? "movie" : "tv";
  const got = tmdbId ? await lookupByTmdbId(kind, tmdbId) : null;
  if (got?.state === "unanswered") throw new Error("TMDB does not answer; the match is unchanged, try again later");
  const meta = got?.state === "found" ? got.value : null;
  if (tmdbId && !meta) throw new Error(`TMDB has no ${kind === "movie" ? "movie" : "series"} ${tmdbId}`);
  const lists = new Map<string, Map<string, any>>();
  let matched: number | null = null;
  for (const v of versions) {
    const resolvedId = await applyMatch(v, kind, meta, tmdbId, lists);
    if (v.id === row.id) matched = resolvedId;
  }
  await withBusyRetry("[MetaEnrich] updating Discover", () => recomputeRepresentatives());
  clearDiscoverCache();
  return { tmdbId: matched, locked: !!tmdbId, versions: versions.length };
}

/**
 * Matches the portal's own people say are wrong (job "imdb-verify", when IMDb matching is on):
 * a title whose IMDb match shares a director or cast member with what the portal lists, while
 * the title it is matched to now does not (and IMDb has that title's people), is matched again
 * through IMDb and logged. Measured on a 133k catalog, where the portal lists people and the two
 * disagree: IMDb's pick agreed with the portal's people 1,181 times, the existing match 32 times
 * (those are never touched). [limit] rows per run, from where the last run stopped.
 */
const IMDB_VERIFY_KEY = "imdb_verify_cursor";
export async function imdbCorrectMatches(limit = 2000): Promise<string> {
  if (!imdbMatchingOn()) return "IMDb matching is off or not built yet";
  const builtAt = await imdbBuiltAt();
  const saved = (await SystemConfig.findByPk(IMDB_VERIFY_KEY))?.value as { builtAt?: number; after?: string } | undefined;
  const after = saved?.builtAt === builtAt ? String(saved?.after ?? "") : "";
  const rows = (await ContentMeta.findAll({
    where: { tmdbId: { [Op.ne]: null }, tmdbIdLocked: null, imdbId: { [Op.like]: "tt%" }, id: { [Op.gt]: after }, portalCategoryId: { [Op.ne]: "local" } },
    attributes: ["id", "type", "name", "imdbId", "poster", "portalCategoryId"],
    order: [["id", "ASC"]],
    limit,
    raw: true,
  })) as any[];
  const lists = new Map<string, Map<string, any>>();
  let checked = 0, corrected = 0;
  for (const row of rows) {
    const it = await portalListItem(lists, row).catch(() => undefined);
    const people: PortalPeople = { directors: it?.director, cast: it?.actors || it?.cast, imdbRating: it?.rating_imdb };
    const { directors, cast } = portalPeopleHashes(people);
    const portalYear = parseInt(String(it?.year || it?.releaseDate || "").slice(0, 4), 10) || 0;
    if (!directors.length && !cast.length && !portalYear) continue;
    checked++;
    const m = await matchImdb(row.name, row.type === "series" ? "series" : "movie", portalYear, people).catch(() => null);
    if (!m || m.imdbId === row.imdbId) continue;
    let why: string;
    if (directors.length || cast.length) {
      // The portal's people decide: they must be shared with IMDb's pick and not with the
      // current title (whose people IMDb knows).
      if (m.evidence !== "director" && m.evidence !== "cast") continue;
      const now = peopleEvidence(directors, cast, (await creditsOf([parseInt(String(row.imdbId).slice(2), 10)])).values().next().value);
      if (!now || now.score > 0) continue;
      why = `${m.evidence} shared with the portal`;
    } else {
      // No people: the portal's year (see yearDecides), else the name. IMDb's pick is the
      // title by its own name and the current one by none of its names, not even a longer
      // one starting with it ("The Moon" matched to Killers of the Flower Moon, "Run" to
      // Chicken Run). Checked against the people where both exist: 419 confirmed, 9
      // contradicted; about 1,300 corrections on a 133k catalog.
      const [now, pick] = await Promise.all([imdbTitleYears(String(row.imdbId)), imdbTitleYears(m.imdbId)]);
      if (yearDecides(row.type === "series" ? "series" : "movie", portalYear, titleYearOf(row.name), now, pick, m.votes)) {
        why = `the portal's year ${portalYear}, not ${now!.year}`;
      } else if (m.ownName && m.votes >= 20 && (await nameFits(row.name, String(row.imdbId))) === false) {
        why = "the name, which the current title does not have";
      } else continue;
    }
    const kind = row.type === "movie" ? "movie" : "tv";
    const portalId = String(row.id).replace(/^(movie|series)_/, "");
    const cacheKey = kind === "movie" ? `tmdb_movie_${portalId}` : `tmdb_tv_${portalId}`;
    try {
      const fresh = await tmdbMetaViaImdb(kind, row.name, portalYear ? String(portalYear) : "", people);
      if (fresh?.state !== "found" || fresh.value.imdbId !== m.imdbId) continue; // TMDB must confirm the same IMDb title (no answer: left as it is)
      await xtreamCache.set(cacheKey, fresh.value);
      const resolved = await resolveMeta(kind, cacheKey, row.name, portalYear ? String(portalYear) : "", [], [], row.poster || null, null, people);
      if (!resolved.tmdbId) continue;
      await upsertContent(row.id, row.type, row.name, resolved, row.portalCategoryId || "", "row");
      corrected++;
      logger.info(`[MetaEnrich] IMDb corrected "${row.name}": ${row.imdbId} -> ${m.imdbId} (${why})`);
    } catch (e: any) {
      logger.error(`[MetaEnrich] IMDb correction ${row.name}: ${e.message}`);
    }
  }
  const last = rows.length ? String(rows[rows.length - 1].id) : after;
  await SystemConfig.upsert({ key: IMDB_VERIFY_KEY, value: { builtAt, after: rows.length < limit ? "￿" : last } });
  if (corrected) { await recomputeRepresentatives(); clearDiscoverCache(); }
  return rows.length ? `${rows.length} matched titles looked at, ${checked} with people or a year from the portal, ${corrected} corrected` : "every matched title checked against this index";
}

const IMDB_CURSOR_KEY = "imdb_unmatched_cursor";
export async function imdbRetryUnmatched(limit = 400): Promise<string> {
  if (!imdbMatchingOn()) return "IMDb matching is off or not built yet";
  const builtAt = await imdbBuiltAt();
  const saved = (await SystemConfig.findByPk(IMDB_CURSOR_KEY))?.value as { builtAt?: number; after?: string } | undefined;
  const after = saved?.builtAt === builtAt ? String(saved?.after ?? "") : "";
  const rows = (await ContentMeta.findAll({
    where: { tmdbId: null, id: { [Op.gt]: after }, portalCategoryId: { [Op.ne]: "local" } },
    attributes: ["id", "type", "name", "year", "poster", "portalCategoryId"],
    order: [["id", "ASC"]],
    limit,
    raw: true,
  })) as any[];
  let found = 0, matched = 0;
  const ask = new AskState("IMDb retry");
  const lists = new Map<string, Map<string, any>>(); // category list -> portal id -> item
  let reached = after; // the last row looked at: the cursor never passes rows that were not asked
  for (const row of rows) {
    if (ask.stopped) break;
    reached = String(row.id);
    const it = await portalListItem(lists, row).catch(() => undefined);
    const people: PortalPeople = { directors: it?.director, cast: it?.actors || it?.cast, imdbRating: it?.rating_imdb };
    const m = await matchImdb(row.name, row.type === "series" ? "series" : "movie", parseInt(String(row.year || ""), 10) || 0, people).catch(() => null);
    if (!m) continue;
    found++;
    const kind = row.type === "movie" ? "movie" : "tv";
    const portalId = String(row.id).replace(/^(movie|series)_/, "");
    const cacheKey = kind === "movie" ? `tmdb_movie_${portalId}` : `tmdb_tv_${portalId}`;
    try {
      await xtreamCache.delete(cacheKey);
      const [genres, countries] = await Promise.all([
        ContentGenre.findAll({ where: { contentId: row.id }, attributes: ["value"], raw: true }),
        ContentCountry.findAll({ where: { contentId: row.id }, attributes: ["value"], raw: true }),
      ]);
      const resolved = await resolveMeta(kind, cacheKey, row.name, row.year || "",
        (genres as any[]).map((g) => g.value).filter((v) => v !== UNCATEGORIZED_GENRE), (countries as any[]).map((c) => c.value), row.poster || null, null, people, ask);
      if (resolved.tmdbId) { matched++; await upsertContent(row.id, row.type, row.name, resolved, row.portalCategoryId || "", "row"); }
    } catch (e: any) {
      logger.error(`[MetaEnrich] IMDb retry ${row.name}: ${e.message}`);
    }
  }
  // Stopped: the cursor stays at the last row looked at, the rest is taken next time.
  const last = ask.stopped ? reached : rows.length ? String(rows[rows.length - 1].id) : after;
  await SystemConfig.upsert({ key: IMDB_CURSOR_KEY, value: { builtAt, after: !ask.stopped && rows.length < limit ? "￿" : last } });
  if (matched) clearDiscoverCache();
  return rows.length ? `${rows.length} unmatched titles checked, ${found} found on IMDb, ${matched} matched` : "every unmatched title checked against this index";
}

/**
 * Generation 1: a second TMDB pass over titles that never matched, now that tmdbQueries()
 * also tries the name without a glued-on year, without a ": Season N to current" tail and
 * the part before a colon. Only rows where that produces a query the old search never
 * sent are retried, at the usual throttle, so this is minutes rather than hours.
 */
export async function retryUnmatched(): Promise<void | false> {
  const rows = (await ContentMeta.findAll({
    where: { tmdbId: null },
    attributes: ["id", "type", "name", "year", "poster", "portalCategoryId"],
    raw: true,
  })) as any[];
  let tried = 0;
  let matched = 0, open = 0;
  const ask = new AskState("retry of unmatched titles");
  for (const row of rows) {
    if (ask.stopped) break;
    const kind = row.type === "movie" ? "movie" : "tv";
    const old = stripReleaseNoise(row.name).toLowerCase();
    if (!tmdbQueries(row.name, row.year || undefined).some((q) => q.query.toLowerCase() !== old)) continue;
    const portalId = String(row.id).replace(/^(movie|series)_/, "");
    const cacheKey = kind === "movie" ? `tmdb_movie_${portalId}` : `tmdb_tv_${portalId}`;
    try {
      // The kept answer goes only when a new one is there: put back when TMDB gives none.
      const kept = await xtreamCache.get<any>(cacheKey);
      await xtreamCache.delete(cacheKey);
      const [genres, countries] = await Promise.all([
        ContentGenre.findAll({ where: { contentId: row.id }, attributes: ["value"], raw: true }),
        ContentCountry.findAll({ where: { contentId: row.id }, attributes: ["value"], raw: true }),
      ]);
      const resolved = await resolveMeta(
        kind,
        cacheKey,
        row.name,
        row.year || "",
        (genres as any[]).map((g) => g.value).filter((v) => v !== UNCATEGORIZED_GENRE),
        (countries as any[]).map((c) => c.value),
        row.poster || null,
        null,
        undefined,
        ask,
      );
      tried++;
      if (resolved.unanswered) { open++; if (kept !== undefined) await xtreamCache.set(cacheKey, kept); }
      if (resolved.tmdbId) {
        matched++;
        await upsertContent(row.id, row.type, row.name, resolved, row.portalCategoryId || "", "row");
      }
    } catch (e: any) {
      logger.error(`[MetaEnrich] retry ${row.name}: ${e.message}`);
    }
    if (tried % 200 === 0 && tried > 0) logger.info(`[MetaEnrich] retry: ${tried} tried, ${matched} matched`);
  }
  logger.info(`[MetaEnrich] retry of unmatched titles done: ${tried} tried, ${matched} newly matched (of ${rows.length} unmatched)`);
  if (ask.stopped || tooManyOpen(open, tried)) return false;
}

/**
 * Generation 2: names with a channel in front ("Zee5 : Manemagalu") get their cleaned name
 * and, for unmatched rows, their group recomputed without it, and are searched on TMDB
 * again by the bare title.
 */
async function recleanChannelNames(): Promise<void | false> {
  const rows = (await ContentMeta.findAll({
    attributes: ["id", "type", "name", "year", "tmdbId", "poster", "portalCategoryId", "trimmedName"],
    raw: true,
  })) as any[];
  let recleaned = 0;
  let matched = 0, open = 0;
  const ask = new AskState("channel names re-cleaned");
  for (const row of rows) {
    const trimmed = displayNameOf(row.type, row.name);
    const hasChannel = !!channelOf(row.name);
    if (trimmed === row.trimmedName && !hasChannel) continue;
    recleaned++;
    // Matched rows, and unmatched ones without a channel (the old pattern had mangled
    // "Star Wars ..." / "Colors of Love"): only the cleaned name and the name-based group.
    if (row.tmdbId || !hasChannel) {
      await ContentMeta.update(
        row.tmdbId ? { trimmedName: trimmed } : { trimmedName: trimmed, groupKey: groupKeyFor(row.type, row.name, row.year, null, row.portalCategoryId) },
        { where: { id: row.id } },
      );
      continue;
    }
    const kind = row.type === "movie" ? "movie" : "tv";
    const portalId = String(row.id).replace(/^(movie|series)_/, "");
    const cacheKey = kind === "movie" ? `tmdb_movie_${portalId}` : `tmdb_tv_${portalId}`;
    try {
      const kept = await xtreamCache.get<any>(cacheKey);
      await xtreamCache.delete(cacheKey);
      const [genres, countries] = await Promise.all([
        ContentGenre.findAll({ where: { contentId: row.id }, attributes: ["value"], raw: true }),
        ContentCountry.findAll({ where: { contentId: row.id }, attributes: ["value"], raw: true }),
      ]);
      const resolved = await resolveMeta(
        kind, cacheKey, row.name, row.year || "",
        (genres as any[]).map((g) => g.value).filter((v) => v !== UNCATEGORIZED_GENRE),
        (countries as any[]).map((c) => c.value),
        row.poster || null,
        null,
        undefined,
        ask,
      );
      if (resolved.unanswered) {
        open++;
        // No answer: only the cleaned name and group change; description, poster and the kept answer stay.
        if (kept !== undefined) await xtreamCache.set(cacheKey, kept);
        await ContentMeta.update({ trimmedName: trimmed, groupKey: groupKeyFor(row.type, row.name, row.year, null, row.portalCategoryId) }, { where: { id: row.id } });
        continue;
      }
      if (resolved.tmdbId) matched++;
      // Also rewrites trimmedName and groupKey from the new cleaning.
      await upsertContent(row.id, row.type, row.name, resolved, row.portalCategoryId || "", "row");
    } catch (e: any) {
      logger.error(`[MetaEnrich] reclean ${row.name}: ${e.message}`);
    }
  }
  logger.info(`[MetaEnrich] names re-cleaned: ${recleaned} rows, ${matched} channel titles newly matched on TMDB`);
  if (ask.stopped || tooManyOpen(open, recleaned)) return false;
}

export async function enrichContentMeta(options: { includeBackdropBackfill?: boolean } = {}): Promise<void> {
  if (titlesByRust()) {
    await askTitles("enrich", { backdrops: !!options.includeBackdropBackfill });
    return;
  }
  if (isEnriching) {
    logger.warn("[MetaEnrich] enrichment already in progress — skipping this request");
    return;
  }
  isEnriching = true;
  try {
    // Fix-ups first: the regroup step repairs Discover within minutes of startup.
    await runFixups();
    await enrichFromTvmaze();
    await syncImdbRatings();
    await enrichFromOmdb();
    const ask = new AskState("enrichment");
    await enrichMovies(ask);
    await enrichSeries(ask);
    await backfillPortalCategoryIds();
    if (options.includeBackdropBackfill) {
      await backfillBackdrops();
    }
    await recomputeRepresentatives();
    clearDiscoverCache();
  } finally {
    isEnriching = false;
  }
}
