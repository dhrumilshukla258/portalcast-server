// Writes rust/tests/cases/enrich-run.json: what Node's enrichment asks of TMDB, OMDb, TVmaze and IMDb's
// ratings file, in which order and when, and what it leaves in the database (metaEnrichment.ts
// enrichMovies, enrichSeries, enrichLocalTitle, enrichContentMeta, sweepHiddenProgress; omdb.ts; tvmaze.ts;
// imdbRatings.ts; providerDates.ts; episodeWatch.ts). Each scenario is a small database of invented titles
// and a list of steps; per step the questions with their answers and the tables that changed.
// rust/crates/titles/src/enrich_run.rs and enrich_sources.rs take the same steps: they may ask nothing else, and must
// leave the same rows. Nothing leaves this process, and time passes only in the pauses of src/content.
// Run: node scripts/in-temp.mjs rust/tests/cases/gen-enrich-run.ts
import "./provider-stand-in"; // first: from here on no connection leaves this machine
import axios from "axios"; // the instance src/ uses (an `import()` gives another one)
import fs from "fs";
import Module from "module";
import os from "os";
import path from "path";
import { Readable } from "stream";
import zlib from "zlib";

const folder = fs.mkdtempSync(path.join(os.tmpdir(), "pc-gen-enrich-run-"));
process.env.TZ = "Asia/Kolkata"; // provider dates without a zone are the server's local time
process.env.JWT_SECRET = "test-secret-for-the-enrich-run-cases-only-9876543210";
process.env.SQLITE_DB_PATH = folder;
for (const name of ["TMDB_API_READ_TOKEN", "OMDB_API_KEY", "OMDB_DAILY_LIMIT"]) delete process.env[name];
const here = path.dirname(new URL(import.meta.url).pathname.replace(/^\/([A-Za-z]:)/, "$1"));

// ── time ────────────────────────────────────────────────────────────────────────────────────
const RealDate = Date;
const START = RealDate.UTC(2026, 11, 22, 10, 0, 0, 0);
let clock = START;
class StoodDate extends RealDate {
  constructor(...args: any[]) {
    if (args.length) super(...(args as [any]));
    else super(clock);
  }
  static now() { return clock; }
}
globalThis.Date = StoodDate as DateConstructor;
if (new RealDate("2026-01-01 00:00:00").getTime() !== RealDate.UTC(2025, 11, 31, 18, 30)) throw new Error("the zone was not taken");
// A pause in src/content passes at once and moves the clock; everyone else's timers are real.
const realTimeout = globalThis.setTimeout;
(globalThis as any).setTimeout = (run: any, ms = 0, ...args: any[]) => {
  const caller = String(new Error().stack).split("\n")[2] ?? "";
  if (/src[\\/]content[\\/]/.test(caller)) { clock += ms; return setImmediate(run, ...args); }
  if (/src[\\/]services[\\/]xtreamCache/.test(caller)) return setImmediate(run, ...args); // the seasons of a series: not this piece's
  return realTimeout(run, ms, ...args);
};

// What metaEnrichment.ts keeps to itself is handed out here, unchanged.
const proto = (Module as any).prototype;
const compile = proto._compile;
proto._compile = function (this: any, code: string, file: string, ...rest: any[]) {
  if (!file.replace(/\\/g, "/").endsWith("src/content/metaEnrichment.ts")) return compile.call(this, code, file, ...rest);
  const end = code.lastIndexOf("\n})()");
  if (end < 0) throw new Error("tsx no longer wraps modules this way");
  return compile.call(this, `${code.slice(0, end)}\n;globalThis.__enrich = { enrichSeries };${code.slice(end)}`, file, ...rest);
};

// ── what is outside ─────────────────────────────────────────────────────────────────────────
type Row = Record<string, any>;
/** {json}, {status} or {away: true}. */
type Reply = { json?: any; status?: number; away?: boolean };
type World = Record<string, Reply | Reply[]>;
const ok = (json: any): Reply => ({ json });
const AWAY: Reply = { away: true };

let world: World = {};
let begun = clock;
let asks: Row[] = [];
function reply(to: string, ask: string): Reply {
  const known = world[`${to} ${ask}`];
  let got: Reply;
  if (Array.isArray(known)) got = known.length > 1 ? known.shift()! : known[0];
  else if (known) got = known;
  else if (world[`${to} *`]) got = world[`${to} *`] as Reply;
  else if (to !== "tmdb") got = { status: 404 };
  else if (ask.startsWith("/search/")) got = ok({ page: 1, results: [] });
  else if (ask.startsWith("/find/")) got = ok({ movie_results: [], tv_results: [] });
  else if (ask === "/configuration") got = ok({ images: {} });
  else got = { status: 404 };
  asks.push({ at: clock - begun, to, ask, ...got });
  return got;
}
function give(got: Reply): any {
  if (got.away) throw Object.assign(new Error("socket hang up"), { code: "ECONNRESET" });
  if (got.status) throw Object.assign(new Error(`status ${got.status}`), { response: { status: got.status } });
  return { data: structuredClone(got.json) };
}
async function outside(url: string, config: any): Promise<any> {
  const tmdb = "https://api.themoviedb.org/3", tvmaze = "https://api.tvmaze.com";
  if (url.startsWith(tmdb)) return give(reply("tmdb", url.slice(tmdb.length)));
  if (url.startsWith(tvmaze)) return give(reply("tvmaze", url.slice(tvmaze.length)));
  if (url === "https://www.omdbapi.com/") return give(reply("omdb", `key ${OMDB.indexOf(config.params.apikey) + 1} ${config.params.i}`));
  if (url === "https://datasets.imdbws.com/title.ratings.tsv.gz") {
    const { data } = give(reply("ratings", "file"));
    return { data: Readable.from([zlib.gzipSync(data)]) };
  }
  throw new Error(`asked outside: ${url}`);
}
const OMDB = [1, 2].map((n) => `made-up-${n}-${Math.random().toString(36).slice(2)}`);

const EXTRA = "&include_image_language=null,en";
const filmPath = (id: number) => `tmdb /movie/${id}?append_to_response=credits,videos,keywords,images,external_ids,release_dates${EXTRA}`;
const showPath = (id: number) => `tmdb /tv/${id}?append_to_response=credits,videos,keywords,images,external_ids,content_ratings,aggregate_credits${EXTRA}`;
const searchPath = (kind: "movie" | "tv", q: string, year?: string) => `tmdb /search/${kind}?query=${encodeURIComponent(q)}&language=en-US${year ? `&${kind === "movie" ? "year" : "first_air_date_year"}=${year}` : ""}`;
const findPath = (id: string) => `tmdb /find/${id}?external_source=imdb_id`;
const film = (id: number, title: string, extra: Row = {}) => ok({
  id, title, original_title: title, release_date: "2019-03-04", original_language: "en", overview: `What happens in "${title}".`, poster_path: `/p${id}.jpg`, backdrop_path: `/b${id}.jpg`,
  genres: [{ id: 18, name: "Drama" }], production_countries: [{ iso_3166_1: "CA", name: "Canada" }], vote_average: 7.36, vote_count: 812, imdb_id: `tt${String(id).padStart(7, "0")}`,
  credits: { cast: [{ id: 11, name: "Ann Actor", character: "Lead", order: 0, gender: 1, profile_path: "/ann.jpg" }], crew: [{ id: 13, name: "Dee Rector", job: "Director", gender: 0 }, { id: 14, name: "Wes Writer", job: "Screenplay" }] },
  videos: { results: [{ site: "YouTube", type: "Trailer", key: `t${id}`, official: true }] }, keywords: { keywords: [{ id: 10051, name: "heist" }] },
  images: { backdrops: [{ file_path: `/w${id}.jpg`, width: 3840, vote_average: 5 }], logos: [{ file_path: `/l${id}.png`, iso_639_1: "en", vote_average: 1 }] },
  release_dates: { results: [{ iso_3166_1: "US", release_dates: [{ certification: "PG-13" }] }] }, runtime: 101, tagline: "Look \\ again", production_companies: [{ name: "Studio One" }], ...extra,
});
const show = (id: number, name: string, extra: Row = {}) => ok({
  id, name, original_name: name, first_air_date: "2015-09-01", original_language: "hi", overview: `About ${name}.`, poster_path: `/p${id}.jpg`, backdrop_path: null, genres: [], origin_country: ["IN", "XK"],
  vote_average: 8, vote_count: 9, external_ids: { imdb_id: null }, created_by: [{ id: 21, name: "Cre Ator", gender: 2 }], credits: { cast: [{ id: 22, name: "Sho Star" }], crew: [] },
  aggregate_credits: { cast: [{ id: 22, name: "Sho Star", roles: [{ character: "Boss" }], order: 0 }] }, videos: { results: [] }, keywords: { results: [] }, images: { backdrops: [], logos: [] },
  content_ratings: { results: [] }, episode_run_time: [42], networks: [{ name: "Net One" }], ...extra,
});
const hits = (...list: Row[]) => ok({ page: 1, results: list });
const hit = (id: number, title: string, extra: Row = {}) => ({ id, title, original_title: title, release_date: "2019-03-04", popularity: 5, ...extra });
const showHit = (id: number, name: string, extra: Row = {}) => ({ id, name, original_name: name, first_air_date: "2015-09-01", popularity: 5, ...extra });

// ── scenarios ───────────────────────────────────────────────────────────────────────────────
interface Step { do: string; [key: string]: any; world?: World }
interface Scenario { name: string; settings?: Row; genres?: [string, string][]; lists?: Record<string, any[]>; kept?: Record<string, any>; tables?: Record<string, Row[]>; imdb?: string[]; steps: Step[] }
const AT = "2026-12-01 08:00:00.000 +00:00";
const DAY = 86_400_000;
const stored = (ms: number) => new RealDate(ms).toISOString().replace("T", " ").replace("Z", " +00:00");
const title = (id: string, extra: Row = {}): Row => ({
  id, type: id.startsWith("series") ? "series" : "movie", name: id, year: "2019", source: "none", enrichedAt: AT, groupKey: `g:${id}`, trimmedName: id, portalCategoryId: "1", isRepresentative: 1, createdAt: AT, updatedAt: AT, ...extra,
});
const progress = (userId: number, mediaId: string, extra: Row = {}) => ({ userId, profileId: 1, mediaId, progress: 0.5, completed: 0, meta: "{\"position\":61}", createdAt: AT, updatedAt: AT, ...extra });
const TODAY = { poster: "https://image.tmdb.org/t/p/w500/k.jpg", backdrop: null, backdropHd: null, overview: "Kept.", rating: 6, ratingCount: 3, imdbId: null, cast: "Ann Actor", director: null, trailerKey: null, tmdbId: 700, genres: ["Crime"], originalLanguage: "en", countries: [], keywordIds: [9748], releaseYear: "2007" };
const DETAILS = { tagline: null, ageRating: null, runtime: 61.5, studios: ["Studio Two"], collection: null, originalTitle: "Kept", premiered: null, logo: null, people: [{ kind: "cast", name: "Ann Actor", role: null, order: 0, tmdbPersonId: 11, photo: null }] };
const zorblats = (n: number, from = 100) => Array.from({ length: n }, (_, i) => ({ stream_id: from + i, name: `Zorblat ${"ABCDEFGHIJKLMNOP"[i]}x`, genres_str: "Drama", stream_icon: `http://portal.invalid/${i}.jpg` }));
const SLOT = 2 ** 48;
const FIXUPS = ["regroup-v1", "regroup-turkish", "reclean-services", "reclean-channels-2", "reclean-short-codes", "season-parts-match", "regroup-seasons", "regroup-punctuation", "rematch-one-word-names", "seal-progress-links", "seal-progress-links-2", "seal-progress-links-3", "backfill-credits", "fix-year-mismatches", "backfill-ratings-creators", "backfill-details", "backfill-details-2", "retry-unmatched", "reclean-channels"];
const done = { key: "meta_fixup_steps", value: JSON.stringify(FIXUPS), createdAt: AT, updatedAt: AT };

const SCENARIOS: Scenario[] = [
  {
    name: "new films",
    genres: [["movie", "*"], ["movie", "5"], ["movie", "6"], ["movie", "7"], ["movie", "8"], ["series", "5"]],
    lists: {
      "vod_streams_*": [{ stream_id: 1, name: "Not Read" }],
      vod_streams_5: [
        { stream_id: 1, name: "Glass Orchard 4K", year: "2019-01-01", genres_str: "Drama, Hindi ", country: "India", stream_icon: "http://portal.invalid/1.jpg", plot: "The portal's plot." },
        { stream_id: "2", name: "Copper Moon 1973", added: "1761000000", genres_str: "", stream_icon: "" },
        { stream_id: 3, name: "Nobody Knows Zorblat", genres_str: "Hindi Films", plot: "-", description: "Not shown." },
        { stream_id: 4, name: "Kept Today" }, { stream_id: 5, name: "Kept None", country: "India", description: "It's a plot" }, { stream_id: 6, name: "Kept Older", year: 2007 },
        { stream_id: 7, name: "Already There" }, { stream_id: 8, name: "Open One" },
      ],
      vod_streams_7: [
        { stream_id: 1, name: "Glass Orchard 4K" }, { stream_id: 9, name: "" }, { stream_id: 10, name: "Willow Gate: The Return" }, { stream_id: 11, name: "Half" }, { stream_id: 12, name: "Refused Zorblat" },
        { stream_id: 13, name: "Gone Zorblat" }, { stream_id: 14, name: "Kept Without Details" },
      ],
      vod_streams_8: [],
    },
    kept: {
      tmdb_movie_4: { ...TODAY, details: DETAILS }, tmdb_movie_5: { _not_found: true }, tmdb_movie_6: { ...TODAY, tmdbId: 701, rating: undefined, details: DETAILS }, tmdb_movie_14: { ...TODAY, tmdbId: 702, details: null, genres: [] },
    },
    // movie_4 was hidden and is back: what the admin chose for it was kept aside.
    tables: { system_config: [{ key: "kept_title:movie_4", value: JSON.stringify({ artLocked: { poster: "mine.png", v: 1 }, tmdbIdLocked: 700, poster: "local-art:cmovie_4:poster:1", backdrop: null, backdropHd: null, logo: null }), createdAt: AT, updatedAt: AT }], content_meta: [title("movie_7"), title("movie_8", { name: "Open One", enrichedAt: null, poster: "http://portal.invalid/8.jpg", overview: "Portal." })] },
    steps: [{
      do: "new_titles",
      world: {
        [searchPath("movie", "Glass Orchard", "2019")]: hits(hit(499, "Glass Orchards", { popularity: 90 }), hit(500, "Glass Orchard")),
        [filmPath(500)]: film(500, "Glass Orchard"),
        [searchPath("movie", "Copper Moon 1973", "")]: hits(hit(510, "Copper Moon", { release_date: "2017-05-05" })),
        [searchPath("movie", "Copper Moon", "1973")]: hits(hit(511, "Copper Moon", { release_date: "1973-01-01" })),
        [filmPath(511)]: film(511, "Copper Moon", { release_date: "1973-01-01", poster_path: null, overview: "", vote_count: 0, imdb_id: "", genres: [], runtime: 0, videos: null, images: { backdrops: [{ file_path: "/small.jpg", width: 800 }], logos: [] } }),
        [searchPath("movie", "Kept Older", "2007")]: hits(hit(520, "Kept Older", { release_date: "2008-01-01" })),
        [filmPath(520)]: film(520, "Kept Older"),
        [searchPath("movie", "Open One")]: hits(hit(530, "Open One")),
        [filmPath(530)]: film(530, "Open One"),
        [searchPath("movie", "Willow Gate")]: hits(hit(540, "Willow Gate"), hit(541, "Willow Gate Two")),
        [filmPath(540)]: film(540, "Willow Gate"),
        [searchPath("movie", "Half")]: hits(hit(550, "The Half of Zorblat", { popularity: 99 })),
        [searchPath("movie", "Refused Zorblat")]: { status: 500 },
        [searchPath("movie", "Gone Zorblat")]: hits(hit(560, "Gone Zorblat")),
      },
    }],
  },
  {
    name: "new shows",
    genres: [["series", "3"], ["series", "4"]],
    lists: {
      series_list_3: [
        { series_id: 30, name: "Lantern Bay : Season 3", releaseDate: "2021-01-01", genre: "Hindi Web Series", cover: "http://portal.invalid/30.jpg", plot: "P", director: "Dee", cast: "", actors: "Sho Star" },
        { series_id: 0, name: "No Id" }, { series_id: 31, name: "Zee5 : Harbor Song" }, { series_id: 32, name: "Season 1. Night Ferry" }, { series_id: 33, name: "", releaseDate: "" },
      ],
      series_list_4: [{ series_id: 30, name: "Lantern Bay : Season 3" }, { series_id: 31, name: "Zee5 : Harbor Song" }],
    },
    steps: [{
      do: "new_titles",
      world: {
        [searchPath("tv", "Lantern Bay", "2021")]: hits(), [searchPath("tv", "Lantern Bay")]: hits(showHit(600, "Lantern Bay")), [showPath(600)]: show(600, "Lantern Bay"),
        [searchPath("tv", "Harbor Song")]: hits(showHit(601, "Harbor Song")), [showPath(601)]: AWAY,
        [searchPath("tv", "Night Ferry")]: hits(showHit(602, "Night Ferry", { first_air_date: "" })), [showPath(602)]: show(602, "Night Ferry", { first_air_date: "", poster_path: null }),
      },
    }],
  },
  {
    name: "TMDB away, and back after a restart",
    genres: [["movie", "5"], ["series", "3"]],
    lists: { vod_streams_5: [...zorblats(13), { stream_id: 200, name: "Kept Today" }], series_list_3: [{ series_id: 7, name: "Zorblat Nights" }, { series_id: 8, name: "Open Nights" }] },
    kept: { tmdb_movie_200: { ...TODAY, details: DETAILS } },
    tables: { content_meta: [title("movie_101", { name: "Zorblat Bx", enrichedAt: null, overview: "As it was." }), title("series_8", { enrichedAt: null, tmdbId: 5, source: "tmdb" })] },
    steps: [
      { do: "new_titles", world: { "tmdb *": { status: 429 } } },
      { do: "new_titles", world: { "tmdb *": AWAY } },
      { do: "restart" },
      { do: "new_titles", world: { [searchPath("movie", "Zorblat Ax")]: hits(hit(800, "Zorblat Ax")), [filmPath(800)]: film(800, "Zorblat Ax") } },
      { do: "new_titles", world: {} },
    ],
  },
  {
    name: "titles TMDB refuses one by one do not end the pass",
    genres: [["movie", "5"]],
    lists: { vod_streams_5: zorblats(12) },
    steps: [{ do: "new_titles", world: { "tmdb *": { status: 422 }, "tmdb /configuration": ok({ images: {} }) } }],
  },
  {
    name: "no key",
    settings: { tmdbToken: "" },
    genres: [["movie", "5"]],
    lists: { vod_streams_5: zorblats(12) },
    steps: [{ do: "new_titles", world: {} }, { do: "local", id: "movie_L1", kind: "movie", name: "Glass Orchard", year: "2019", tmdb: null }, { do: "local", id: "movie_L2", kind: "movie", name: "Glass Orchard", year: null, tmdb: 500 }, { do: "local", id: "movie_L2", kind: "movie", name: "Glass Orchard", year: null, tmdb: 500 }],
  },
  {
    name: "found through IMDb",
    settings: { imdbMatching: true },
    genres: [["movie", "5"]],
    lists: { vod_streams_5: [
      { stream_id: 1, name: "Glass Orchard Hindi", year: "2019" }, { stream_id: 2, name: "Copper Moon" }, { stream_id: 3, name: "Willow Gate" }, { stream_id: 4, name: "Not On Imdb" }, { stream_id: 5, name: "Amber Tide" }, { stream_id: 6, name: "Slate Harbor" },
    ] },
    imdb: ["Glass Orchard", "Copper Moon", "Willow Gate", "Amber Tide", "Slate Harbor"],
    steps: [{
      do: "new_titles",
      world: {
        [findPath("tt0000901")]: ok({ movie_results: [{ id: 500 }], tv_results: [] }), [filmPath(500)]: film(500, "Glass Orchard", { imdb_id: null }),
        [findPath("tt0000902")]: ok({ movie_results: [], tv_results: [{ id: 9 }] }), [searchPath("movie", "Copper Moon")]: hits(hit(511, "Copper Moon")), [filmPath(511)]: film(511, "Copper Moon"),
        [findPath("tt0000903")]: ok({ movie_results: [{ id: 404 }] }), [findPath("tt0000904")]: { status: 503 }, [findPath("tt0000905")]: ok({ movie_results: [{ id: 505 }] }), [filmPath(505)]: { status: 401 },
      },
    }],
  },
  {
    name: "library titles",
    tables: {
      content_meta: [title("movie_L5", { tmdbId: 700, source: "tmdb", portalCategoryId: "local", poster: "p" }), title("movie_L6", { portalCategoryId: "local" })],
      content_genres: [{ contentId: "movie_L5", value: "Drama", isRepresentative: 1 }],
    },
    kept: { tmdb_local_movie_L8_702: { ...TODAY, tmdbId: 702, details: DETAILS } },
    steps: [
      { do: "local", id: "movie_L1", kind: "movie", name: "Glass Orchard", year: "2019", tmdb: null, world: { [searchPath("movie", "Glass Orchard", "2019")]: hits(hit(500, "Glass Orchard")), [filmPath(500)]: film(500, "Glass Orchard") } },
      { do: "local", id: "movie_L1", kind: "movie", name: "Glass Orchard", year: "2019", tmdb: null, world: {} },
      { do: "local", id: "movie_L1", kind: "movie", name: "Glass Orchard", year: "2019", tmdb: 511, world: { [filmPath(511)]: film(511, "Copper Moon") } },
      { do: "local", id: "movie_L1", kind: "movie", name: "Glass Orchard", year: "2019", tmdb: 512, world: { "tmdb *": AWAY } },
      { do: "local", id: "series_L2", kind: "series", name: "Lantern Bay", year: null, tmdb: 404, world: {} },
      { do: "local", id: "series_L3", kind: "series", name: "Lantern Bay", year: null, tmdb: 600, world: { "tmdb *": { status: 500 } } },
      { do: "local", id: "series_L3", kind: "series", name: "Lantern Bay", year: null, tmdb: 600, world: { "tmdb *": { status: 500 } } },
      { do: "local", id: "series_L3", kind: "series", name: "Lantern Bay", year: null, tmdb: 600, world: { [showPath(600)]: show(600, "Lantern Bay") } },
      { do: "local", id: "movie_L5", kind: "movie", name: "Kept", year: null, tmdb: null, world: { "tmdb *": AWAY } },
      { do: "local", id: "movie_L7", kind: "movie", name: "Nobody Knows", year: null, tmdb: null, world: {} },
      { do: "local", id: "movie_L8", kind: "movie", name: "Kept Pinned", year: "1999", tmdb: 702, world: {} },
    ],
  },
  {
    name: "a whole pass",
    settings: { omdbKeys: OMDB, omdbDailyLimit: 3 },
    genres: [["movie", "5"], ["series", "3"]],
    lists: {
      vod_streams_5: [{ stream_id: 1, name: "New Zorblat" }, { stream_id: 60, name: "a" }, { stream_id: "61", name: "b" }],
      series_list_3: [{ series_id: 62, name: "c" }],
    },
    kept: { tvmaze_series_series_27: { id: 5 } },
    tables: {
      system_config: [done, { key: "imdb_ratings_synced_at", value: String(START - 21 * 3600_000), createdAt: AT, updatedAt: AT }],
      content_meta: [
        title("series_20", { name: "Lantern Quay S02", trimmedName: "Lantern Quay", year: "2016" }), title("series_21", { name: "Fuzzy Zorblat", year: "2015" }), title("series_22", { name: "Zee5 : Night Ferry", year: "2014" }),
        title("series_23", { name: "Too New", year: "2013" }), title("series_24", { name: "Which Year", year: "2012", cast: "Mine", poster: "mine", rating: 5 }), title("series_25", { name: "Full Already", cast: "C", overview: "O" }), title("series_26", { name: "Hidden Copy", isRepresentative: 0, groupKey: "g:series_20" }),
        title("series_27", { name: "Asked Before" }), title("series_28", { name: "X", year: null }), title("series_29", { name: "No Such Page", year: "2011" }),
        title("movie_40", { tmdbId: 900, source: "tmdb", imdbId: "tt0000040", year: "2020", backdropCheckedAt: AT }), title("movie_41", { tmdbId: 901, source: "tmdb", imdbId: "tt0000041", year: "2021", backdropCheckedAt: AT, rtRating: "12%", metascore: 5 }),
        title("movie_42", { tmdbId: 902, source: "tmdb", imdbId: "tt0000042", year: "2022", omdbCheckedAt: stored(START - 91 * DAY), backdropCheckedAt: AT }), title("movie_43", { tmdbId: 903, source: "tmdb", imdbId: "tt0000043", year: "2023", omdbCheckedAt: stored(START - 89 * DAY), backdropCheckedAt: AT }),
        title("movie_44", { tmdbId: 900, source: "tmdb", imdbId: "tt0000040", isRepresentative: 0, groupKey: "g:movie_40", enrichedAt: "2026-11-01 08:00:00.000 +00:00", backdropCheckedAt: AT }), title("movie_45", { tmdbId: 904, source: "tmdb", imdbId: "tt0000045", year: "2019", backdropCheckedAt: AT }),
        title("movie_60", { portalCategoryId: null }), title("movie_61", { portalCategoryId: null }), title("series_62", { portalCategoryId: null, cast: "c", overview: "o" }), title("movie_63", { portalCategoryId: null }),
        title("movie_70", { tmdbId: 970, source: "tmdb" }), title("movie_71", { tmdbId: 971, source: "tmdb", backdrop: "mine", artLocked: "{\"backdrop\":\"b.jpg\"}" }), title("movie_72", { tmdbId: 972, source: "tmdb", backdrop: "old" }), title("series_73", { tmdbId: 973, source: "tmdb", backdrop: "old", cast: "c", overview: "o" }),
      ],
    },
    steps: [
      {
        do: "pass", backdrops: true,
        world: {
          "tvmaze /search/shows?q=Lantern%20Quay": ok([{ show: { id: 1, name: "Lantern Quay!", premiered: "2014-01-01", summary: "<p>By the <b>quay</b> &amp; more&#39;s</p>", image: { medium: "http://tvmaze.invalid/m.jpg" }, rating: { average: 7.2 }, network: { name: "Quay TV" } } }, { show: { id: 2, name: "Lantern" } }]),
          "tvmaze /shows/1?embed[]=cast&embed[]=crew": ok({ id: 1, _embedded: { cast: [{ person: { name: "Ann Actor" } }, { person: {} }, { person: { name: "Ben Player" } }], crew: [{ type: "Creator", person: { name: "Cre Ator" } }, { type: "Producer", person: { name: "Pro" } }] } }),
          "tvmaze /search/shows?q=Fuzzy%20Zorblat": ok([{ show: { id: 3, name: "Fuzzy Zorblats" } }]),
          "tvmaze /search/shows?q=Night%20Ferry": ok([{ show: { id: 4, name: "Night Ferry", premiered: "1990-01-01", network: { name: "Other" } } }, { show: { id: 5, name: "Night Ferry", premiered: null, webChannel: { name: "ZEE5 India" }, summary: null, rating: { average: null } } }]),
          "tvmaze /shows/5?embed[]=cast&embed[]=crew": ok({ id: 5, _embedded: { cast: [], crew: [] } }),
          "tvmaze /search/shows?q=Too%20New": ok([{ show: { id: 6, name: "Too New", premiered: "2020-01-01" } }]),
          "tvmaze /search/shows?q=Which%20Year": ok([{ show: { id: 7, name: "Which Year", premiered: "1980-01-01" } }, { show: { id: 8, name: "which year", premiered: "2013-01-01", summary: "Plain.", image: { original: "http://tvmaze.invalid/o.jpg" }, rating: { average: 9 } } }]),
          "tvmaze /shows/8?embed[]=cast&embed[]=crew": ok({ id: 8, _embedded: { cast: [{ person: { name: "Cast Away" } }], crew: [] } }),
          "ratings file": ok("tconst\taverageRating\tnumVotes\ntt0000040\t7.1\t1500\ntt0000041\t0\t10\r\ntt9999999\t9\t9\ntt0000043\t8\t20"),
          "omdb key 1 tt0000041": ok({ Response: "True", Ratings: [{ Source: "Internet Movie Database", Value: "7/10" }, { Source: "Rotten Tomatoes", Value: "91%" }], Metascore: "77" }),
          "omdb key 1 tt0000040": ok({ Response: "False", Error: "Request limit reached!" }),
          "omdb key 2 tt0000040": ok({ Response: "True", Ratings: [{ Source: "Rotten Tomatoes", Value: "8%" }], Metascore: "N/A" }),
          "omdb key 2 tt0000045": ok({ Response: "False", Error: "Incorrect IMDb ID." }),
          "omdb key 2 tt0000042": { status: 401 },
          [filmPath(970)]: film(970, "Backdrop"), [filmPath(972)]: film(972, "None", { images: { backdrops: [] }, backdrop_path: null }), [showPath(973)]: { status: 500 },
        },
      },
      { do: "restart" },
      { do: "pass", backdrops: false, world: { "omdb *": { away: true } } },
    ],
  },
  {
    name: "the ratings file away",
    settings: { tvmazeEnabled: false },
    tables: { system_config: [done], content_meta: [
      title("movie_40", { imdbId: "tt0000040", imdbRating: 5, imdbVotes: 7 }),
      // Votes a little higher or lower are left as they are; a twentieth more or less, a new rating, or none before is written.
      ...[[1000, 5], [1000, 5], [1000, 5], [1000, 5], [19, 5], [20, 5], [1000, 5], [null, null], [0, 5]].map(([imdbVotes, imdbRating], i) => title(`movie_${50 + i}`, { imdbId: `tt00000${50 + i}`, imdbVotes, imdbRating })),
    ] },
    steps: [{ do: "pass", backdrops: false, world: { "ratings file": AWAY } }, { do: "pass", backdrops: false, world: { "ratings file": ok("tconst\taverageRating\tnumVotes\ntt0000040\t5\t7\n" + [[5, 1049], [5, 1050], [5, 951], [5, 950], [5, 20], [5, 19], [5.1, 1001], [6, 3], [5, 1]].map(([a, v], i) => `tt00000${50 + i}\t${a}\t${v}\n`).join("")) } }],
  },
  {
    name: "the provider's dates",
    genres: [["movie", "*"], ["movie", "5"], ["movie", "6"], ["movie", "9"], ["series", "3"], ["series", "4"]],
    lists: {
      vod_streams_5: ["1761000000", 1761000000123, "", null, "0", "2025-05-01 10:00:00", "2025-05-01", "2025-05-01T10:00:00Z", "2025-05-01 10:00", "2025-05-01T10:00:00+02:00", "soon", "0000-00-00 00:00:00", "4000000000", " 1761000000 ", true, "2025-05-01 10:00:00.250", 1761000000.7, "2000-01-01 02:00:00"].map((added, i) => ({ stream_id: i + 1, added })),
      vod_streams_6: [{ stream_id: 1, added: "1750000000" }, { stream_id: 2, added: "1790000000" }, { added: "1750000000" }, null, { stream_id: 50, added: "1750000000" }],
      series_list_3: [{ series_id: 1, last_modified: "1750000000", added: "1760000000" }, { series_id: 2, added: "1760000000" }, { series_id: 3, last_modified: "", added: "1760000000" }],
      series_list_4: [{ series_id: 1, last_modified: "1755000000" }, { series_id: 2, last_modified: "1700000000" }],
    },
    tables: { content_meta: [...Array.from({ length: 18 }, (_, i) => title(`movie_${i + 1}`)), title("series_1"), title("series_2", { providerAddedAt: 1760000000 }), title("series_3", { providerAddedAt: 5 })] },
    steps: [{ do: "dates" }, { do: "dates" }],
  },
  {
    name: "new episodes of what is watched",
    genres: [["series", "3"], ["series", "*"], ["series", "4"]],
    lists: { series_list_3: [1, 2, 3, 4].map((series_id) => ({ series_id })), series_list_4: [5, 6, 7, 8, 9].map((n) => ({ series_id: String(n) })) },
    tables: {
      content_meta: [1, 2, 3, 4, 5, 6, 7].map((n) => title(`series_${n}`, n === 3 ? { providerEpisodeAt: Math.floor(START / 1000) + 5 } : {})),
      user_progress: [
        progress(1, "1", { meta: "{\"type\":\"series\"}", updatedAt: stored(START - 1 * DAY) }), progress(1, "9001", { meta: "{\"type\":\"series\",\"mediaId\":2}", updatedAt: stored(START - 2 * DAY) }), progress(2, "3", { meta: "{\"catalogId\":\"series_3\"}", updatedAt: stored(START - 3 * DAY) }),
        progress(2, "9002", { meta: "{\"type\":\"series\",\"catalogId\":\"series_4\",\"mediaId\":\"5\"}", updatedAt: stored(START - 4 * DAY) }), progress(2, "movie_1", { meta: "{\"type\":\"movie\"}", updatedAt: stored(START - 1 * DAY) }), progress(3, "series_5", { meta: "{\"type\":\"series\"}", updatedAt: stored(START - 5 * DAY) }),
        progress(3, "6", { meta: "{\"type\":\"series\"}", updatedAt: stored(START - 31 * DAY) }), progress(3, "77", { meta: "{\"type\":\"series\"}", updatedAt: stored(START - 1 * DAY) }), progress(3, "7", { meta: "not json", updatedAt: stored(START - 1 * DAY) }),
      ],
      system_config: [{ key: "episode_watch", value: JSON.stringify({ 1: { n: 2, at: START - DAY }, 2: { n: 1, at: START - 2 * DAY }, 3: { n: 1, at: START - 3 * DAY }, 5: { n: 1, at: START - 3600_000 }, 99: { n: 4, at: START - 61 * DAY }, 98: { n: 4, at: START - 59 * DAY } }), createdAt: AT, updatedAt: AT }],
    },
    steps: [
      { do: "episodes", episodes: { 1: [""], 2: ["", ""], 3: ["", ""], 4: ["2026-12-20 10:00:00", "2026-12-01 10:00:00"] } },
      { do: "wait", ms: 21 * 3600_000 },
      { do: "episodes", episodes: { 1: ["", "", ""], 2: [], 3: null, 4: ["2026-12-20 10:00:00", "2026-12-01 10:00:00", "2026-12-20 10:00:00"], 5: ["2020-01-01 10:00:00", "2020-01-01 10:00:00"] } },
      { do: "wait", ms: 21 * 3600_000 },
      { do: "episodes", episodes: { 1: null, 2: null, 3: null, 4: ["x"], 5: ["x"] } },
    ],
  },
  {
    name: "hidden titles",
    lists: { vod_streams_1: [{ stream_id: "11" }, { stream_id: 12 }], vod_streams_2: [], series_list_1: [{ series_id: 31 }] },
    tables: {
      content_meta: [title("movie_13")],
      user_progress: ["movie_10", "movie_11", "movie_13", "movie_14", "movie_15", "movie_16", "movie_17", "movie_18", "movie_19", "series_30", `movie_${SLOT + 5}`].flatMap((id) => [progress(1, id), progress(2, id, { completed: 1 })]),
      system_config: [{ key: "hidden_titles", createdAt: AT, updatedAt: AT, value: JSON.stringify({
        movie_10: { category: "1", at: START - 8 * DAY }, movie_11: { category: "1", at: START - 8 * DAY }, movie_13: { category: "1", at: START - 8 * DAY }, movie_14: { category: "1", at: START - 6 * DAY }, movie_15: { category: "2", at: START - 9 * DAY },
        movie_16: { category: "*", at: START - 8 * DAY }, movie_17: { category: "7", at: START - 8 * DAY }, movie_18: { category: "1", at: START - 7 * DAY }, movie_19: { category: "1", at: START - 8 * DAY }, series_30: { category: "1", at: START - 8 * DAY }, [`movie_${SLOT + 5}`]: { category: "1", at: START - 8 * DAY },
      }) }],
    },
    steps: [
      { do: "hidden", compared: ["1"], all: ["1", "2"], native: false, titles: { 10: [], 16: [{ id: "16" }], 17: null, 18: [], 19: [], 30: "no list" } },
      { do: "hidden", compared: ["2"], all: ["1", "2"], native: false, titles: { 15: [], 17: [] } },
      { do: "hidden", compared: ["1"], all: ["1", "2"], native: true, titles: { 19: [], 30: [] } },
    ],
  },
];

const TABLES: Record<string, string> = {
  content_meta: "id", content_genres: "contentId, id", content_countries: "contentId, id", content_themes: "contentId, id", people: "id", title_people: "titleKey, rowid", system_config: "key", user_progress: "userId, mediaId",
};

async function main() {
  (axios as any).get = outside;
  const { initDB, databasePath } = await import("../../../src/db");
  await initDB();
  const { loadSettings, saveSetting } = await import("../../../src/config/settings");
  await loadSettings();
  const me = await import("../../../src/content/metaEnrichment");
  const { enrichSeries } = (globalThis as any).__enrich;
  const { xtreamCache, clearXtreamMem, decodeCacheValue, invalidateSeriesSourceCache } = await import("../../../src/services/xtreamCache");
  const { fillProviderDates } = await import("../../../src/content/providerDates");
  const { checkWatchedSeries } = await import("../../../src/content/episodeWatch");
  const { serverManager } = await import("../../../src/serverManager");
  const { imdbKey } = await import("../../../src/content/imdbIndex");
  const { Genre } = await import("../../../src/models/Genre");
  const { viewersReady } = await import("../../../src/content/viewers");
  const reloadViewers = (await import("../../../src/content/viewers") as any).repointProgress;

  const sqlite3 = ((await import("sqlite3")) as any).default;
  const open = (file: string) => new Promise<any>((yes, no) => { const db = new sqlite3.Database(file, (e: any) => (e ? no(e) : yes(db))); });
  const raw = await open(databasePath);
  raw.configure("busyTimeout", 5000);
  const run = (db: any, sql: string, args: any[] = []) => new Promise<Row[]>((yes, no) => db.all(sql, args, (e: any, rows: Row[]) => (e ? no(e) : yes(rows))));
  const q = (sql: string, args: any[] = []) => run(raw, sql, args);
  await q("PRAGMA foreign_keys=OFF");
  const insert = (table: string, row: Row) => q(`INSERT INTO \`${table}\` (${Object.keys(row).map((c) => `\`${c}\``).join(", ")}) VALUES (${Object.keys(row).map(() => "?").join(", ")})`, Object.values(row));

  const isList = (key: string) => /^(vod_streams|series_list|series_info|portal_series_source)/.test(key);
  const dump = async () => {
    const out: Record<string, Row[]> = {};
    for (const [t, order] of Object.entries(TABLES)) {
      const rows = (await q(`SELECT * FROM \`${t}\` ORDER BY ${order}`)).map((r) => Object.fromEntries(Object.entries(r).filter(([k, v]) => v !== null && !(k === "id" && t.startsWith("content_") && t !== "content_meta"))));
      out[t] = rows.filter((r) => t !== "system_config" || (!String(r.key).startsWith("setting:") && !/^(content_sweep|profile)/.test(r.key)));
    }
    out.kept = [];
    for (const r of await q("SELECT * FROM xtream_cache ORDER BY key")) if (!isList(r.key)) out.kept.push({ key: r.key, value: await decodeCacheValue(r.value), expiresAt: r.expiresAt });
    return out;
  };

  /** The provider of a step; what it is asked is written down. */
  const provider = (step: Step) => {
    const ask = (op: string) => async (args: any) => {
      if (step.do === "episodes") {
        const has = step.episodes[args.movieId];
        if (!args.seasonId) asks.push({ to: "series_info", ask: String(args.movieId) });
        if (has === null) throw new Error("the portal is down");
        if (!args.seasonId) return { js: { data: [{ id: "900", is_season: true, season_number: "1" }] } };
        return { js: { data: args.page === 1 ? (has ?? []).map((date_add: string, i: number) => ({ id: `${args.movieId}00${i}`, is_episode: true, series_number: i + 1, date_add })) : [] } };
      }
      const has = step.titles[String(args.movieId)];
      // A list without a total is no clear answer; movie_19's has none.
      const js = String(args.movieId) === "19" || !Array.isArray(has) ? { data: has } : { total_items: has.length, data: has };
      asks.push({ to: "provider", ask: `${op} ${JSON.stringify(args)}`, ...(has === null ? { away: true } : { json: { js } }) });
      if (has === null || has === undefined) throw new Error("the portal is down");
      return { js };
    };
    return { getMovies: ask("movies"), getSeries: ask("series") };
  };

  async function take(step: Step): Promise<any> {
    (serverManager as any).getProvider = () => provider(step);
    (serverManager as any).providerSlot = () => 0;
    switch (step.do) {
      case "new_titles": { const ask = new me.AskState("enrichment"); await me.enrichMovies(ask); await enrichSeries(ask); return undefined; }
      case "local":
        try { return { matched: (await me.enrichLocalTitle({ contentId: step.id, type: step.kind, name: step.name, year: step.year, tmdbId: step.tmdb })) ?? null }; } catch (e: any) { return { refused: /does not answer/.test(e.message) }; }
      case "pass": await me.enrichContentMeta({ includeBackdropBackfill: step.backdrops }); return undefined;
      case "dates": return await fillProviderDates();
      case "episodes": {
        await viewersReady();
        await reloadViewers("no such row", "no such row");
        const said = await checkWatchedSeries();
        const infos: Row = {};
        // An answer without episodes is not kept (the cache still has the one before): what was read is the empty one.
        for (const a of asks) infos[a.ask] = step.episodes[a.ask] === null ? null : step.episodes[a.ask].length === 0 ? { episodes: { 1: [] } } : await xtreamCache.get(`series_info_${a.ask}`);
        step.infos = infos;
        return said;
      }
      case "hidden":
        await q("DELETE FROM xtream_cache WHERE key = 'portal_series_source'");
        if (step.native) await xtreamCache.set("portal_series_source", "native");
        clearXtreamMem();
        invalidateSeriesSourceCache();
        await me.sweepHiddenProgress(new Set(step.compared), new Set(step.all), clock);
        return undefined;
      case "restart": clearXtreamMem(); return undefined;
      case "wait": clock += step.ms; return undefined;
      default: throw new Error(step.do);
    }
  }

  const out: any[] = [];
  for (const s of SCENARIOS) {
    for (const t of [...Object.keys(TABLES), "xtream_cache", "sqlite_sequence"]) await q(`DELETE FROM \`${t}\``);
    clearXtreamMem();
    clock = START;
    await Genre.destroy({ where: {} });
    const settings: Row = { tmdbToken: "made-up", omdbKeys: [], omdbDailyLimit: 900, tvmazeEnabled: true, imdbMatching: false, ...s.settings };
    for (const [k, v] of Object.entries(settings)) await saveSetting(k, v);
    for (const [type, id] of s.genres ?? []) await Genre.create({ id: `1_${type}_${id}`, title: id, type, profileId: 1 } as any);
    for (const [t, rows] of Object.entries(s.tables ?? {})) for (const r of rows) await insert(t, r);
    for (const [k, v] of Object.entries({ ...s.lists, ...s.kept })) await xtreamCache.set(k, v);
    let imdb: string | undefined;
    if (s.imdb) {
      imdb = "CREATE TABLE titles (id INTEGER PRIMARY KEY, kind INTEGER NOT NULL, year INTEGER NOT NULL, endYear INTEGER NOT NULL, votes INTEGER NOT NULL, rating INTEGER NOT NULL); CREATE TABLE names (key TEXT NOT NULL, id INTEGER NOT NULL, own INTEGER NOT NULL); CREATE TABLE credits (id INTEGER PRIMARY KEY, d BLOB NOT NULL); CREATE TABLE meta (k TEXT PRIMARY KEY, v TEXT); "
        + s.imdb.map((name, i) => `INSERT INTO titles VALUES (${901 + i}, 1, 2019, 0, 500, 70); INSERT INTO names VALUES ('${imdbKey(name)}', ${901 + i}, 1);`).join(" ");
      const db = await open(path.join(folder, "imdb.db"));
      await new Promise<void>((yes, no) => db.exec(imdb, (e: any) => (e ? no(e) : yes())));
      await new Promise<void>((yes) => db.close(() => yes()));
    }
    let known = await dump();
    const recorded: any = {
      name: s.name,
      settings: { key: !!settings.tmdbToken, omdb: settings.omdbKeys.length, omdbLimit: settings.omdbDailyLimit, tvmaze: settings.tvmazeEnabled }, ...(imdb ? { imdb } : {}),
      genres: await q("SELECT * FROM genres"), lists: s.lists ?? {}, before: known, steps: [],
    };
    for (const step of s.steps) {
      clock += 61_007;
      begun = clock;
      asks = [];
      world = { ...step.world };
      const answer = await take(step);
      const { world: _, episodes: __, titles: ___, ...told } = step;
      const now = await dump();
      const after = Object.fromEntries(Object.entries(now).filter(([t, rows]) => JSON.stringify(rows) !== JSON.stringify(known[t])));
      recorded.steps.push({ ...told, now: begun, asks, ...(answer !== undefined ? { answer } : {}), after });
      known = now;
    }
    out.push(recorded);
  }
  const kept = out.at(-1).steps.every((x: any) => !x.after.user_progress || x.after.user_progress.some((r: Row) => r.mediaId === "movie_19"));
  if (!kept) throw new Error("Node ended the progress of movie_19, whose list had no total");
  if (!out[0].steps[0].asks.length) throw new Error("the stand-in was not asked");
  const text = JSON.stringify({ scenarios: out }) + "\n";
  for (const secret of OMDB) if (text.includes(secret)) throw new Error("a key was recorded");
  const file = path.join(here, "enrich-run.json");
  fs.writeFileSync(file, text);
  console.log(`enrich-run.json: ${out.length} scenarios, ${out.reduce((n, s) => n + s.steps.length, 0)} steps, ${out.reduce((n, s) => n + s.steps.reduce((m: number, x: any) => m + x.asks.length, 0), 0)} questions, ${fs.statSync(file).size} bytes`);
  for (const s of out) console.log(`  ${s.name}: ${s.steps.map((x: any) => `${x.do} ${x.asks.length}`).join(", ")}`);
}

main().then(() => process.exit(0), (e) => { console.error(e); process.exit(1); });
