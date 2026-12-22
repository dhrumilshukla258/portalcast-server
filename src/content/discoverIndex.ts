// In-memory Discover index — answers /discover/facets and /discover/browse without
// touching SQLite on the hot path.
//
// Measured on a copy of the live database (117k content_meta rows, 94k representative,
// 209k genre / 107k country / 10k theme tags), the per-request SQL this replaces took:
//   facets (4 GROUP BYs)           ~4.1 s   (languages alone 3.2 s: wide-row reads)
//   browse page, no filter         0.6–3.9 s (sorted ~94k rows to return 40)
//   browse count, genre "Drama"    2.9 s    (27,750 PK lookups into wide rows)
// and the old result cache expired every 10 minutes, so those costs recurred.
//
// Layout (built once per invalidation, ~2 MB):
//   - every representative title gets a RANK = its position in "newest enrichment first"
//     order; ids/type/language are parallel arrays indexed by rank
//   - each genre/country/theme value maps to an ascending Int32Array of ranks (postings)
//   - facet counts are precomputed per type ("all", "movie", "series")
// A browse is then: intersect the postings of the selected tags (smallest list first,
// binary-search probes into the others), skip ranks failing type/language/hidden, and
// slice the page — O(smallest posting · log) worst case, O(page) for the unfiltered
// feed. Only the 40 rows of the page are read from SQLite (by primary key).
//
// Invalidation: clearDiscoverCache() (enrichment runs, content-manager edits, duplicate
// reconciliation) drops the index and schedules a background rebuild; a request arriving
// before it finishes joins the same build (single-flight). Built at startup too.
// Held on demand (content/discoverHold.ts) a clear only drops it: the next request that needs it
// builds it, never joining a build that began before the clear, and it goes after 10 idle minutes.
// Facet counts count each (title, value) once: the live tag tables hold some duplicate
// rows, which the old GROUP BY counted twice. Hidden
// titles are applied at query time from the override generation, so hiding/unhiding a
// title is reflected immediately without a rebuild.

import { channelOf, languageOfCategory, languageCodeOfName } from "@/content/titleClean";
import { audioLanguageOf } from "@/content/seasonParts";
import { readGenres } from "@/infra/storage";
import { getActiveProfileId } from "@/routes/stalkerV2/shared";
import { QueryTypes } from "sequelize";
import { sequelize } from "@/db";
import { logger } from "@/infra/logger";
import { holdOnDemand, knownCatalogChange, stopRoutineBuildForRead, withHeavyLock } from "@/content/catalog/store";
import { discoverOnDemand, onHoldSweep, HOLD_IDLE_MS } from "@/content/discoverHold";
import { onSettingChange } from "@/config/settings";

export type TagKind = "genre" | "country" | "theme" | "network";
type TypeKey = "all" | "movie" | "series";

const TYPE_MOVIE = 1;
const TYPE_SERIES = 2;

export interface DiscoverIndex {
  ids: string[];                 // rank -> content_meta.id
  type: Uint8Array;              // rank -> TYPE_MOVIE | TYPE_SERIES | 0
  lang: Int32Array;              // rank -> index into langs (-1 = none): the original language
  /** Language code -> ascending ranks of titles with that audio: their original language or
   *  any copy's ("HINDI | DUBBED", "Movie - Tamil"). What the language filter means. */
  audio: Map<string, Int32Array>;
  langs: string[];
  langIndex: Map<string, number>;
  /** rank -> IMDb score x10 (75 = 7.5), the highest of the title's copies with 20+ votes
   *  (the rating cards show, content/titleRatings.ts); 0 = none. The IMDb rating filter. */
  imdb: Uint8Array;
  /** "movie:10" -> the copies of that type in portal category 10 (shown in Admin › Content manager). */
  categoryCounts: Map<string, number>;
  rankOf: Map<string, number>;   // id -> rank
  postings: Record<TagKind, Map<string, Int32Array>>;
  facets: Record<TypeKey, {
    genres: { value: string; count: number }[];
    countries: { value: string; count: number }[];
    themes: { value: string; count: number }[];
    languages: { value: string; count: number }[];
    networks: { value: string; count: number }[];
    /** "8" -> titles rated 8+ on IMDb, for each of IMDB_STEPS. */
    imdbRatings: { value: string; count: number }[];
  }>;
  builtAt: number;
}

let current: DiscoverIndex | null = null;
let building: Promise<DiscoverIndex> | null = null;
let buildingGen = 0; // the generation `building` reads
let lastUsed = 0;
let generation = 0; // bumped on invalidate so a build started before it is not kept

let rebuildTimer: ReturnType<typeof setTimeout> | null = null;

const dropListeners: (() => void)[] = [];
/** Runs `fn` when the index is let go while holding on demand (what was made from it goes too). */
export function onDiscoverDrop(fn: () => void): void { dropListeners.push(fn); }
function drop(): void {
  current = null;
  for (const fn of dropListeners) fn();
}

/** Drop the index and, unless held on demand, rebuild it shortly after (debounced), so no request waits on it. */
export function invalidateDiscoverIndex(): void {
  generation++;
  current = null;
  if (rebuildTimer) clearTimeout(rebuildTimer);
  rebuildTimer = null;
  if (discoverOnDemand()) { drop(); return; }
  rebuildTimer = setTimeout(() => {
    rebuildTimer = null;
    if (discoverOnDemand()) return; // switched since
    getDiscoverIndex().catch((e) => logger.error(`[discoverIndex] rebuild failed: ${e?.message ?? e}`));
  }, 2000);
  rebuildTimer.unref?.();
}

// Held on demand: let go after HOLD_IDLE_MS without a use.
onHoldSweep((now) => {
  if (building || now - lastUsed < HOLD_IDLE_MS) return;
  if (current) logger.info(`[discoverIndex] not used for ${HOLD_IDLE_MS / 60_000} minutes; dropped from memory`);
  drop();
});
// Switched to "always": built now, as at start. To "onDemand": the sweep lets it go.
onSettingChange((key) => { if (key === "discoverHold") primeDiscoverIndex(); });

/** Whether the index is held (tests). */
export const discoverIndexHeld = (): boolean => current !== null;

let counted: { key: string; counts: Promise<Map<string, number>> } | null = null;
/**
 * DiscoverIndex.categoryCounts, for Admin, without building the index for it: the held index's,
 * else one GROUP BY, kept until the catalog changes.
 */
export async function titlesPerCategory(): Promise<Map<string, number>> {
  if (current) return current.categoryCounts;
  const change = knownCatalogChange(); // null: nothing logs changes, so nothing is kept
  const key = `${generation}.${change}`;
  if (change !== null && counted?.key === key) return counted.counts;
  const counts = countTitles();
  if (change !== null) {
    const entry = { key, counts };
    counted = entry;
    counts.catch(() => { if (counted === entry) counted = null; });
  }
  return counts;
}
async function countTitles(): Promise<Map<string, number>> {
  const rows = await sequelize.query<{ type: string; portalCategoryId: string; n: number }>(
    "SELECT type, portalCategoryId, COUNT(*) AS n FROM content_meta WHERE groupKey IS NOT NULL AND portalCategoryId IS NOT NULL AND portalCategoryId NOT IN ('', 'local') GROUP BY type, portalCategoryId",
    { type: QueryTypes.SELECT },
  );
  return new Map(rows.map((r) => [`${r.type}:${r.portalCategoryId}`, Number(r.n)]));
}

/** Each type's copies in a provider category ("movie:10" counts), for Admin. */
export function categoryTypeCounts(counts: Map<string, number> | undefined, categoryId: string): { movie: number; series: number } {
  return { movie: counts?.get(`movie:${categoryId}`) ?? 0, series: counts?.get(`series:${categoryId}`) ?? 0 };
}

/**
 * Whether a provider category is listed under Movies or Series: every category the provider
 * sends for that type is, unless the admin said what it holds (Admin › Content manager, per
 * profile). Nothing is decided from its titles (owner 2026-11-04: an automatic split was
 * removed; the provider's lists and the series field stay the method).
 */
export function categoryListedUnder(type: "movie" | "series", holds?: "movie" | "series" | "both"): boolean {
  if (!holds || holds === "both") return true;
  return holds === type;
}

/** Build at startup in the background (server.ts); nothing when held on demand. */
export function primeDiscoverIndex(): void {
  if (discoverOnDemand()) return;
  getDiscoverIndex().catch((e) => logger.error(`[discoverIndex] startup build failed: ${e?.message ?? e}`));
}

export async function getDiscoverIndex(): Promise<DiscoverIndex> {
  lastUsed = Date.now();
  if (current) return current;
  const onDemand = discoverOnDemand();
  // On demand, a request after a clear does not take a build that began before it: it waits for
  // that one to end and builds again. (Kept always, it joins, and the rebuild follows by itself.)
  const older = onDemand && building && buildingGen !== generation ? building : null;
  if (building && !older) return building;
  let gen = generation;
  buildingGen = gen;
  const build = async (): Promise<DiscoverIndex> => {
    if (current) return current;
    gen = generation; // a clear while this waited: what is read now is after it
    buildingGen = gen;
    return buildIndex();
  };
  // The catalog held on demand: one big thing at a time (catalog/store.ts). Not otherwise: a
  // request that needs the index would then wait for a routine catalog build.
  const start = (): Promise<DiscoverIndex> => {
    if (!holdOnDemand()) return build();
    if (onDemand) stopRoutineBuildForRead(); // nobody built it ahead: a viewer is waiting
    return withHeavyLock(build);
  };
  const p: Promise<DiscoverIndex> = (older ? older.then(start, start) : start())
    .then((idx) => {
      if (gen === generation) current = idx;
      lastUsed = Date.now();
      return idx;
    })
    .finally(() => { if (building === p) building = null; });
  building = p;
  return p;
}

/** The IMDb rating filter's choices: "at least 9", "at least 8", ... */
export const IMDB_STEPS = [9, 8, 7, 6, 5] as const;

function typeKeyOf(t: number): TypeKey { return t === TYPE_MOVIE ? "movie" : t === TYPE_SERIES ? "series" : "all"; }

/**
 * "movie:18" -> "gu" for the active source's categories named after one language; "*:18" when
 * only one type has that category id (series listed in VOD categories on some portals).
 */
async function categoryLanguages(): Promise<{ langs: Map<string, string>; titles: Map<string, string> }> {
  const profileId = await getActiveProfileId();
  const out = new Map<string, string>();
  // Every category's name by "type:id" ("movie:18" -> "GUJARATI | MOVIES"), "*:id" as above.
  const titles = new Map<string, string>();
  const any = new Map<string, string | null>();
  for (const t of ["movie", "series"] as const) {
    for (const g of await readGenres(t, profileId)) {
      const id = String(g.id ?? "");
      if (!id) continue;
      titles.set(`${t}:${id}`, String(g.title ?? ""));
      if (!titles.has(`*:${id}`)) titles.set(`*:${id}`, String(g.title ?? ""));
      const l = languageOfCategory(g.title);
      if (!l) continue;
      out.set(`${t}:${id}`, l);
      any.set(id, any.has(id) && any.get(id) !== l ? null : l);
    }
  }
  for (const [id, l] of any) if (l) out.set(`*:${id}`, l);
  return { langs: out, titles };
}

async function buildIndex(): Promise<DiscoverIndex> {
  const t0 = Date.now();
  // Served from idx_content_meta_discover (db/index.ts) — a covering index, so this reads
  // the narrow index only, never the wide content_meta rows, and comes back pre-sorted.
  const rows = await sequelize.query<{ id: string; type: string; originalLanguage: string | null }>(
    "SELECT id, type, originalLanguage FROM content_meta WHERE isRepresentative = 1 ORDER BY enrichedAt DESC, id ASC",
    { type: QueryTypes.SELECT },
  );
  const n = rows.length;
  const ids = new Array<string>(n);
  const type = new Uint8Array(n);
  const lang = new Int32Array(n);
  const langs: string[] = [];
  const langIndex = new Map<string, number>();
  const rankOf = new Map<string, number>();
  const setLang = (r: number, l: string) => {
    let li = langIndex.get(l);
    if (li === undefined) { li = langs.length; langs.push(l); langIndex.set(l, li); }
    lang[r] = li;
  };
  for (let r = 0; r < n; r++) {
    const row = rows[r];
    ids[r] = row.id;
    rankOf.set(row.id, r);
    type[r] = row.type === "movie" ? TYPE_MOVIE : row.type === "series" ? TYPE_SERIES : 0;
    if (row.originalLanguage) setLang(r, row.originalLanguage);
    else lang[r] = -1;
  }
  // Titles TMDB has no language for (most often: not matched at all) take their provider
  // category's ("GUJARATI | MOVIES"), so the language filter finds them too. TMDB's own
  // language is never replaced.
  const imdb = new Uint8Array(n);
  const categoryCounts = new Map<string, number>();
  const audioLists = new Map<string, number[]>();
  const addAudio = (code: string, r: number) => {
    let list = audioLists.get(code);
    if (!list) audioLists.set(code, (list = []));
    list.push(r);
  };
  try {
    const { langs: byCategory, titles } = await categoryLanguages();
    if (byCategory.size > 0) {
      const missing = await sequelize.query<{ id: string; type: string; portalCategoryId: string | null }>(
        "SELECT id, type, portalCategoryId FROM content_meta WHERE isRepresentative = 1 AND (originalLanguage IS NULL OR originalLanguage = '') AND portalCategoryId IS NOT NULL",
        { type: QueryTypes.SELECT },
      );
      for (const m of missing) {
        const r = rankOf.get(m.id);
        if (r === undefined || lang[r] !== -1) continue;
        const l = byCategory.get(`${m.type}:${m.portalCategoryId}`) ?? byCategory.get(`*:${m.portalCategoryId}`);
        if (l) setLang(r, l);
      }
    }
    // Every copy's audio counts for its title: a Hollywood film in "HINDI | DUBBED" is found
    // under Hindi as well as English (owner, 2026-11-03: the category is the audio).
    // The same scan gives each title's IMDb score (any copy's: they share one rating).
    const copies = await sequelize.query<{ id: string; type: string; groupKey: string; name: string; portalCategoryId: string | null; isRepresentative: number; imdbRating: number | null; imdbVotes: number | null }>(
      "SELECT id, type, groupKey, name, portalCategoryId, isRepresentative, imdbRating, imdbVotes FROM content_meta WHERE groupKey IS NOT NULL",
      { type: QueryTypes.SELECT },
    );
    const repOf = new Map<string, number>();
    for (const c of copies) if (c.isRepresentative) { const r = rankOf.get(c.id); if (r !== undefined) repOf.set(`${c.type}|${c.groupKey}`, r); }
    for (const c of copies) {
      if (c.portalCategoryId && c.portalCategoryId !== "local") {
        const k = `${c.type}:${c.portalCategoryId}`;
        categoryCounts.set(k, (categoryCounts.get(k) ?? 0) + 1);
      }
      const r = repOf.get(`${c.type}|${c.groupKey}`);
      if (r === undefined) continue;
      if ((Number(c.imdbVotes) || 0) >= 20) imdb[r] = Math.max(imdb[r], imdbScore(c.imdbRating));
      if (!c.portalCategoryId || c.portalCategoryId === "local") continue;
      const title = titles.get(`${c.type}:${c.portalCategoryId}`) ?? titles.get(`*:${c.portalCategoryId}`);
      const code = languageCodeOfName(audioLanguageOf(c.name, title));
      if (code) addAudio(code, r);
    }
  } catch (e: any) {
    logger.warn(`[discoverIndex] category languages skipped: ${e?.message ?? e}`);
  }
  for (let r = 0; r < n; r++) if (lang[r] >= 0) addAudio(langs[lang[r]], r);
  const audio = new Map<string, Int32Array>();
  for (const [code, list] of audioLists) {
    const arr = Int32Array.from(list).sort();
    let w = 0;
    for (let i = 0; i < arr.length; i++) if (i === 0 || arr[i] !== arr[i - 1]) arr[w++] = arr[i];
    audio.set(code, w === arr.length ? arr : arr.slice(0, w));
  }

  const tables: Record<Exclude<TagKind, "network">, string> = { genre: "content_genres", country: "content_countries", theme: "content_themes" };
  const postings = { genre: new Map(), country: new Map(), theme: new Map(), network: new Map() } as Record<TagKind, Map<string, Int32Array>>;
  // The channel a title airs on comes from its name ("Zee5 : Manemagalu"); only names with
  // a separator can carry one, so the scan reads just those.
  const channelRows = (await sequelize.query<{ id: string; name: string }>(
    "SELECT id, name FROM content_meta WHERE isRepresentative = 1 AND (instr(name, ':') > 0 OR instr(name, '|') > 0 OR instr(name, ' - ') > 0)",
    { type: QueryTypes.SELECT },
  )).flatMap((row) => {
    const channel = channelOf(row.name);
    return channel ? [{ contentId: row.id, value: channel }] : [];
  });
  for (const kind of [...Object.keys(tables), "network"] as TagKind[]) {
    const tagRows = kind === "network" ? channelRows : await sequelize.query<{ contentId: string; value: string }>(
      `SELECT contentId, value FROM ${tables[kind as Exclude<TagKind, "network">]} WHERE isRepresentative = 1`,
      { type: QueryTypes.SELECT },
    );
    const lists = new Map<string, number[]>();
    for (const tr of tagRows) {
      const r = rankOf.get(tr.contentId);
      if (r === undefined) continue; // tag row for a title that is no longer representative
      let list = lists.get(tr.value);
      if (!list) lists.set(tr.value, (list = []));
      list.push(r);
    }
    for (const [value, list] of lists) {
      const arr = Int32Array.from(list).sort();
      // a title tagged twice with the same value would double-count; dedupe in place
      let w = 0;
      for (let i = 0; i < arr.length; i++) if (i === 0 || arr[i] !== arr[i - 1]) arr[w++] = arr[i];
      postings[kind].set(value, w === arr.length ? arr : arr.slice(0, w));
    }
  }

  const facets = {} as DiscoverIndex["facets"];
  for (const tk of ["all", "movie", "series"] as TypeKey[]) {
    const want = tk === "movie" ? TYPE_MOVIE : tk === "series" ? TYPE_SERIES : -1;
    const count = (arr: Int32Array) => {
      if (want === -1) return arr.length;
      let c = 0;
      for (let i = 0; i < arr.length; i++) if (type[arr[i]] === want) c++;
      return c;
    };
    const tagFacet = (kind: TagKind) => [...postings[kind]]
      .map(([value, arr]) => ({ value, count: count(arr) }))
      .filter((f) => f.count > 0)
      .sort((a, b) => b.count - a.count);
    const languageFacet = [...audio].map(([value, arr]) => ({ value, count: count(arr) })).filter((f) => f.count > 0).sort((a, b) => b.count - a.count);
    const atLeast = new Array<number>(IMDB_STEPS.length).fill(0);
    for (let r = 0; r < n; r++) {
      if (imdb[r] === 0 || (want !== -1 && type[r] !== want)) continue;
      for (let i = 0; i < IMDB_STEPS.length; i++) if (imdb[r] >= IMDB_STEPS[i] * 10) atLeast[i]++;
    }
    facets[tk] = {
      genres: tagFacet("genre"),
      countries: tagFacet("country"),
      themes: tagFacet("theme"),
      networks: tagFacet("network"),
      languages: languageFacet,
      imdbRatings: IMDB_STEPS.map((s, i) => ({ value: String(s), count: atLeast[i] })).filter((f) => f.count > 0),
    };
  }

  logger.info(`[discoverIndex] built: ${n} titles, ${postings.genre.size} genres, ${postings.country.size} countries, ${postings.theme.size} themes, ${postings.network.size} channels in ${Date.now() - t0} ms`);
  return { ids, type, lang, audio, langs, langIndex, imdb, categoryCounts, rankOf, postings, facets, builtAt: Date.now() };
}

/** An IMDb score as stored in DiscoverIndex.imdb: 7.5 -> 75; 0 when there is none. */
export function imdbScore(rating: unknown): number {
  const v = Number(rating);
  return v > 0 && v <= 10 ? Math.round(v * 10) : 0;
}

export function facetsFor(idx: DiscoverIndex, type?: string) {
  return idx.facets[type === "movie" || type === "series" ? type : "all"];
}

/** Smallest index i in arr[lo..] with arr[i] >= x (arr ascending). */
function lowerBound(arr: Int32Array, x: number, lo: number): number {
  let hi = arr.length;
  while (lo < hi) { const mid = (lo + hi) >>> 1; if (arr[mid] < x) lo = mid + 1; else hi = mid; }
  return lo;
}

export interface BrowseQuery {
  type?: string;
  language?: string;
  tags: { kind: TagKind; value: string }[];
  /** Titles carrying any of these are left out ("not Horror"). */
  exclude?: { kind: TagKind; value: string }[];
  hidden: Set<string>;
  /** Only titles rated at least this on IMDb (1-10; 20+ votes). */
  minImdb?: number;
  page: number;
  pageSize: number;
}

/** Matching ids for one page (newest first) and the total match count. */
export function browse(idx: DiscoverIndex, q: BrowseQuery): { ids: string[]; total: number } {
  const want = q.type === "movie" ? TYPE_MOVIE : q.type === "series" ? TYPE_SERIES : -1;
  // The language filter: titles with that audio (DiscoverIndex.audio), ranks ascending.
  let langList: Int32Array | null = null;
  if (q.language) {
    langList = idx.audio.get(q.language) ?? null;
    if (!langList || langList.length === 0) return { ids: [], total: 0 };
  }
  const hiddenRanks = new Set<number>();
  for (const id of q.hidden) { const r = idx.rankOf.get(id); if (r !== undefined) hiddenRanks.add(r); }
  // Excluded tags: a binary search in each one's (ascending) postings per candidate.
  const excluded: Int32Array[] = [];
  for (const t of q.exclude ?? []) { const arr = idx.postings[t.kind].get(t.value); if (arr && arr.length) excluded.push(arr); }
  const isExcluded = (r: number) => {
    for (const arr of excluded) { const p = lowerBound(arr, r, 0); if (p < arr.length && arr[p] === r) return true; }
    return false;
  };
  const minImdb = q.minImdb ? imdbScore(q.minImdb) : 0;
  const keep = (r: number) =>
    (want === -1 || idx.type[r] === want) && !hiddenRanks.has(r) &&
    (minImdb === 0 || idx.imdb[r] >= minImdb) &&
    (excluded.length === 0 || !isExcluded(r));

  const start = (q.page - 1) * q.pageSize;
  const end = start + q.pageSize;
  const out: string[] = [];
  let total = 0;
  const take = (r: number) => { if (total >= start && total < end) out.push(idx.ids[r]); total++; };

  if (q.tags.length === 0 && langList) {
    for (let i = 0; i < langList.length; i++) if (keep(langList[i])) take(langList[i]);
    return { ids: out, total };
  }
  if (q.tags.length === 0) {
    const n = idx.ids.length;
    if (want === -1) {
      // Unfiltered feed: the count is arithmetic, the page is a slice (skipping hidden).
      if (hiddenRanks.size === 0 && excluded.length === 0 && minImdb === 0) return { ids: idx.ids.slice(start, Math.min(end, n)), total: n };
    }
    for (let r = 0; r < n; r++) if (keep(r)) take(r);
    return { ids: out, total };
  }

  const lists: Int32Array[] = [];
  for (const t of q.tags) {
    const arr = idx.postings[t.kind].get(t.value);
    if (!arr || arr.length === 0) return { ids: [], total: 0 };
    lists.push(arr);
  }
  if (langList) lists.push(langList);
  lists.sort((a, b) => a.length - b.length);
  const [base, ...rest] = lists;
  const cursors = rest.map(() => 0);
  outer: for (let i = 0; i < base.length; i++) {
    const r = base[i];
    for (let k = 0; k < rest.length; k++) {
      const pos = lowerBound(rest[k], r, cursors[k]);
      cursors[k] = pos;
      if (pos >= rest[k].length) break outer; // this list is exhausted: no later rank can match
      if (rest[k][pos] !== r) continue outer;
    }
    if (keep(r)) take(r);
  }
  return { ids: out, total };
}

export interface RecommendQuery {
  genres: string[];              // the user's top genres (≤ 5)
  languages: string[];           // keep only these original languages (empty = any)
  type?: string;
  exclude: Set<string>;          // watched ids, their whole title groups, hidden titles
  limit: number;
}

/**
 * Representative titles ranked by how many of `genres` they carry (ties: newest first).
 * O(sum of the genres' postings) with a byte counter per rank; replaces a JOIN + GROUP BY
 * that took 1.1–1.5 s per request on the live data.
 */
export function recommend(idx: DiscoverIndex, q: RecommendQuery): string[] {
  const want = q.type === "movie" ? TYPE_MOVIE : q.type === "series" ? TYPE_SERIES : -1;
  let langOk: Set<number> | null = null;
  if (q.languages.length > 0) {
    langOk = new Set();
    for (const l of q.languages) { const li = idx.langIndex.get(l); if (li !== undefined) langOk.add(li); }
    if (langOk.size === 0) return [];
  }
  const overlap = new Uint8Array(idx.ids.length);
  const touched: number[] = [];
  for (const g of q.genres) {
    const arr = idx.postings.genre.get(g);
    if (!arr) continue;
    for (let i = 0; i < arr.length; i++) { const r = arr[i]; if (overlap[r]++ === 0) touched.push(r); }
  }
  // Bucket by overlap count, ranks ascending inside each bucket (= newest first).
  touched.sort((a, b) => a - b);
  const buckets: number[][] = [];
  for (const r of touched) {
    if (want !== -1 && idx.type[r] !== want) continue;
    if (langOk && !langOk.has(idx.lang[r])) continue;
    if (q.exclude.has(idx.ids[r])) continue;
    (buckets[overlap[r]] ??= []).push(r);
  }
  const out: string[] = [];
  for (let c = buckets.length - 1; c >= 1 && out.length < q.limit; c--) {
    const b = buckets[c];
    if (!b) continue;
    for (let i = 0; i < b.length && out.length < q.limit; i++) out.push(idx.ids[b[i]]);
  }
  return out;
}
