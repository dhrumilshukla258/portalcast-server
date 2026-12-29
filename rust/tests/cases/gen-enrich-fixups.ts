// Writes rust/tests/cases/enrich-fixups.json: the one-time repairs of the catalog, "Fix match" and the jobs of
// the IMDb index as Node does them (metaEnrichment.ts runFixups and its steps, recleanForWords, fixPortalMatch,
// imdbRetryUnmatched, imdbCorrectMatches). Each scenario is a small database of invented titles and a list of
// steps; per step what TMDB was asked, when and with which answer, and the tables that changed.
// rust/crates/titles/src/enrich_fixups.rs and match_fix.rs take the same steps: they may ask nothing else, and must leave the
// same rows. Which copy of a title is shown is chosen after each step, as at the end of a pass.
// Not recorded: TMDB away in the middle of an IMDb job, where the cursor stands elsewhere on purpose (match_fix.rs).
// Nor is a title in no list whose year is looked at: Node takes its poster and description (enrich_fixups.rs).
// Nothing leaves this process, and time passes only in the pauses of metaEnrichment.ts.
// Run: node scripts/in-temp.mjs rust/tests/cases/gen-enrich-fixups.ts
import "./provider-stand-in"; // first: from here on no connection leaves this machine
import axios from "axios"; // the instance src/ uses (an `import()` gives another one)
import crypto from "crypto";
import fs from "fs";
import Module from "module";
import os from "os";
import path from "path";

const folder = fs.mkdtempSync(path.join(os.tmpdir(), "pc-gen-enrich-fixups-"));
const SECRET = crypto.randomBytes(24).toString("hex"); // another one each run
process.env.JWT_SECRET = SECRET;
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
// A pause of the pass is over at once and moves the clock; timers outside src/content are real.
const realTimeout = globalThis.setTimeout;
(globalThis as any).setTimeout = (run: any, ms = 0, ...args: any[]) => {
  const caller = String(new Error().stack).split("\n")[2] ?? "";
  if (/src[\\/]content[\\/]metaEnrichment/.test(caller)) { clock += ms; return setImmediate(run, ...args); }
  // Discover's index is built 2 s after a change, beside the pass: nobody waits for it.
  if (/src[\\/]content[\\/]/.test(caller)) return setImmediate(run, ...args);
  return realTimeout(run, ms, ...args);
};

// What metaEnrichment.ts keeps to itself is handed out here, unchanged.
const proto = (Module as any).prototype;
const compile = proto._compile;
proto._compile = function (this: any, code: string, file: string, ...rest: any[]) {
  if (!file.replace(/\\/g, "/").endsWith("src/content/metaEnrichment.ts")) return compile.call(this, code, file, ...rest);
  const end = code.lastIndexOf("\n})()");
  if (end < 0) throw new Error("tsx no longer wraps modules this way");
  return compile.call(this, `${code.slice(0, end)}\n;globalThis.__enrich = { runFixups, isRecleaning: () => recleanRunning };${code.slice(end)}`, file, ...rest);
};

// ── what is outside ─────────────────────────────────────────────────────────────────────────
type Row = Record<string, any>;
/** {json}, {status} or {away: true}. */
type Reply = { json?: any; status?: number; away?: boolean };
type World = Record<string, Reply>;
const ok = (json: any): Reply => ({ json });
const AWAY: Reply = { away: true };

let world: World = {};
let begun = clock;
let asks: Row[] = [];
async function outside(url: string): Promise<any> {
  const tmdb = "https://api.themoviedb.org/3";
  if (!url.startsWith(tmdb)) throw new Error(`asked outside: ${url}`);
  const ask = url.slice(tmdb.length);
  const got = world[ask] ?? world["*"]
    ?? (ask.startsWith("/search/") ? ok({ page: 1, results: [] }) : ask.startsWith("/find/") ? ok({ movie_results: [], tv_results: [] }) : ask === "/configuration" ? ok({ images: {} }) : { status: 404 });
  asks.push({ at: clock - begun, ask, ...got });
  if (got.away) throw Object.assign(new Error("socket hang up"), { code: "ECONNRESET" });
  if (got.status) throw Object.assign(new Error(`status ${got.status}`), { response: { status: got.status } });
  return { data: structuredClone(got.json) };
}

const EXTRA = "&include_image_language=null,en";
const filmPath = (id: number) => `/movie/${id}?append_to_response=credits,videos,keywords,images,external_ids,release_dates${EXTRA}`;
const showPath = (id: number) => `/tv/${id}?append_to_response=credits,videos,keywords,images,external_ids,content_ratings,aggregate_credits${EXTRA}`;
const searchPath = (kind: "movie" | "tv", q: string, year?: string) => `/search/${kind}?query=${encodeURIComponent(q)}&language=en-US${year ? `&${kind === "movie" ? "year" : "first_air_date_year"}=${year}` : ""}`;
const findPath = (id: string) => `/find/${id}?external_source=imdb_id`;
const film = (id: number, title: string, extra: Row = {}) => ok({
  id, title, original_title: title, release_date: "2019-03-04", original_language: "en", overview: `What happens in "${title}".`, poster_path: `/p${id}.jpg`, backdrop_path: `/b${id}.jpg`,
  genres: [{ id: 18, name: "Drama" }], production_countries: [{ iso_3166_1: "CA", name: "Canada" }], vote_average: 7.36, vote_count: 812, imdb_id: `tt${String(id).padStart(7, "0")}`,
  credits: { cast: [{ id: 11, name: "Ann Actor", character: "Lead", order: 0, gender: 1, profile_path: "/ann.jpg" }], crew: [{ id: 13, name: "Dee Rector", job: "Director", gender: 0 }, { id: 14, name: "Wes Writer", job: "Screenplay" }] },
  videos: { results: [{ site: "YouTube", type: "Trailer", key: `t${id}`, official: true }] }, keywords: { keywords: [{ id: 10051, name: "heist" }] },
  images: { backdrops: [], logos: [{ file_path: `/l${id}.png`, iso_639_1: "en", vote_average: 1 }] },
  release_dates: { results: [{ iso_3166_1: "US", release_dates: [{ certification: "PG-13" }] }] }, runtime: 101, tagline: "Look again", production_companies: [{ name: "Studio One" }], ...extra,
});
const show = (id: number, name: string, extra: Row = {}) => ok({
  id, name, original_name: name, first_air_date: "2015-09-01", original_language: "hi", overview: `About ${name}.`, poster_path: `/p${id}.jpg`, backdrop_path: null, genres: [], origin_country: ["IN"],
  vote_average: 8, vote_count: 9, external_ids: { imdb_id: null }, created_by: [{ id: 21, name: "Cre Ator", gender: 2 }], credits: { cast: [{ id: 22, name: "Sho Star" }], crew: [] },
  aggregate_credits: { cast: [{ id: 22, name: "Sho Star", roles: [{ character: "Boss" }], order: 0 }] }, videos: { results: [] }, keywords: { results: [] }, images: { backdrops: [], logos: [] },
  content_ratings: { results: [] }, episode_run_time: [42], ...extra,
});
const hits = (...list: Row[]) => ok({ page: 1, results: list });
const hit = (id: number, title: string, extra: Row = {}) => ({ id, title, original_title: title, release_date: "2019-03-04", popularity: 5, ...extra });
const showHit = (id: number, name: string, extra: Row = {}) => ({ id, name, original_name: name, first_air_date: "2015-09-01", popularity: 5, ...extra });

// ── scenarios ───────────────────────────────────────────────────────────────────────────────
interface Step { do: string; [key: string]: any; world?: World }
interface Scenario { name: string; only?: string[]; steps_done?: Row[]; isImdbOn?: boolean; genres?: [string, string, string?][]; cache?: Record<string, any>; tables?: Record<string, Row[]>; imdb?: ImdbTitle[]; steps: Step[] }
interface ImdbTitle { id: number; name: string; year?: number; votes?: number; own?: number; kind?: number; directors?: string[]; cast?: string[] }
const AT = "2026-12-01 08:00:00.000 +00:00";
const title = (id: string, extra: Row = {}): Row => ({
  id, type: id.startsWith("series") ? "series" : "movie", name: id, year: "2019", source: "none", enrichedAt: AT, groupKey: `g:${id}`, trimmedName: id, portalCategoryId: "1", isRepresentative: 1, createdAt: AT, updatedAt: AT, ...extra,
});
/** A title as an earlier rule grouped and named it. */
const named = (id: string, name: string, extra: Row = {}) => title(id, { name, trimmedName: name, ...extra });
const matched = (tmdbId: number, extra: Row = {}) => ({ tmdbId, source: "tmdb", poster: "http://img.invalid/old.jpg", overview: "The old one's.", ...extra });
const tag = (contentId: string, value: string) => ({ contentId, value, isRepresentative: 1 });
const config = (key: string, value: any) => ({ key, value: JSON.stringify(value), createdAt: AT, updatedAt: AT });
const NONE = { _not_found: true };
const OLD_KEPT = { poster: null, overview: "Kept long ago.", cast: "Ann Actor, Ben Player", director: "Dee Rector", tmdbId: 700 };
const STEPS = ["regroup-v1", "regroup-turkish", "reclean-services", "reclean-channels-2", "reclean-short-codes", "season-parts-match", "regroup-seasons", "regroup-punctuation", "rematch-one-word-names", "seal-progress-links", "seal-progress-links-2", "seal-progress-links-3", "backfill-credits", "fix-year-mismatches", "backfill-ratings-creators", "backfill-details", "backfill-details-2", "retry-unmatched", "reclean-channels"];

/** Titles every rule of grouping has something to say about. */
const TO_GROUP = [
  named("movie_1", "Glass Orchard - Fun Unlimited", { year: "2006" }), named("movie_2", "Glass Orchard: Fun Unlimited", { year: "2006" }), named("movie_3", "Don’t Wake Zorblat!", matched(31)), named("movie_4", "Dont Wake Zorblat 2016", matched(31)),
  named("movie_5", "Zee5 : Copper Moon"), named("movie_6", "Sony Liv : Copper Moon"), named("movie_7", "Copper Moon - Turkish"), named("movie_8", "Willow Gate Hindi 4K", { trimmedName: "Gate" }), named("movie_9", "Willow Gate (Tam)", { trimmedName: "Willow Gate Longer Than Fresh" }),
  named("series_1", "Lantern Bay: Season 2", { year: "2016" }), named("series_2", "Lantern Bay S03", { year: "2018" }), named("series_3", "Lantern Bay", matched(32)), named("series_4", "Lantern Bay S04", matched(32)), named("series_5", "Season 2"), named("series_6", "Urdu Tv Show : Night Ferry"), named("series_7", "Web Series : Night Ferry", { trimmedName: "Web Series : Night Ferry, As Before" }),
  named("movie_10", "Merged Away", { year: null }), named("movie_11", "Pinned Here", matched(33, { tmdbIdLocked: 33 })), named("movie_L1", "Glass Orchard: Fun Unlimited", { portalCategoryId: "local", year: "2006", poster: "p" }), named("movie_12", "", { groupKey: null, trimmedName: null }), named("movie_13", "Turkish Delight", { trimmedName: "Turkish Delight Of Old" }),
];
const MERGES = config("title_merges", [{ type: "movie", from: "movie:merged away:", to: "movie:pinned here:tmdb33", fromName: "Merged Away", toName: "Pinned Here", at: "2026-11-05T10:00:00.000Z" }]);

const SCENARIOS: Scenario[] = [
  ...[["regroup-v1"], ["regroup-turkish"], ["reclean-services"], ["reclean-channels-2"], ["reclean-short-codes", "regroup-seasons", "regroup-punctuation"]].map((only): Scenario => ({
    name: `groups: ${only[0]}`, only, tables: { content_meta: TO_GROUP, content_genres: [tag("movie_1", "Drama"), tag("movie_2", "Drama")], system_config: [MERGES] },
    steps: [{ do: "fixups" }, { do: "fixups" }],
  })),
  {
    name: "word lists changed",
    tables: { content_meta: TO_GROUP },
    steps: [{ do: "words", words: ["Willow ", "a+b", "turkish"] }, { do: "words", words: [] }],
  },
  {
    name: "season parts", only: ["season-parts-match"],
    genres: [["series", "1", "HINDI | SHOWS"], ["series", "2", "TAMIL"], ["movie", "1", "ENGLISH"], ["series", "3", "HINDI DUBBED"]],
    cache: {
      series_list_1: [{ series_id: 1, name: "Lantern Bay S01", genre: "Hindi Web Series", country: "India", cover: "http://portal.invalid/1.jpg", plot: "P", releaseDate: "2014-01-01" }, { series_id: 3 }],
      tmdb_tv_1: NONE,
    },
    tables: {
      content_meta: [
        named("series_1", "Lantern Bay S01"), named("series_2", "Lantern Bay S02", matched(600, { originalTitle: "Lantern Bay", groupKey: "g:bay" })), named("series_3", "Lantern Bay S03", matched(601, { originalTitle: "Something Else", rating: 3, trailerKey: "old" })),
        named("series_4", "Lantern Bay S04", matched(600, { originalTitle: "Lantern Bay" })), named("series_5", "Lantern Bay S05", { portalCategoryId: "2" }), named("series_6", "Lantern Bay S06", matched(602, { originalTitle: "By Hand", tmdbIdLocked: 602 })), named("series_7", "Lantern Bay S07", { portalCategoryId: "3" }),
        named("series_10", "Copper Moon S01"), named("series_11", "Copper Moon", matched(610, { originalTitle: "Copper Moon" })), named("series_12", "Copper Moon", matched(611, { originalTitle: "Copper Moon" })),
        named("series_20", "Gone Show S01"), named("series_21", "Gone Show", matched(404, { originalTitle: "Gone Show" })), named("series_22", "Alone S01"),
        named("series_L9", "Lantern Bay S09", { portalCategoryId: "local" }),
      ],
      content_genres: [tag("series_3", "Crime")],
    },
    steps: [{ do: "fixups", world: { [showPath(600)]: show(600, "Lantern Bay") } }, { do: "fixups" }],
  },
  {
    name: "one-word names", only: ["rematch-one-word-names"],
    cache: { vod_streams_1: [{ stream_id: 1, name: "Zorblat", stream_icon: "http://portal.invalid/1.jpg", genres_str: "Hindi Films", plot: "The portal's." }], tmdb_movie_1: OLD_KEPT },
    tables: {
      content_meta: [
        named("movie_1", "Zorblat", matched(701, { originalTitle: "The Zorblat Orchard", year: "2017", rating: 5, artLocked: "{\"poster\":\"mine.png\",\"v\":1}", poster: "local-art:cmovie_1:poster:1" })), named("movie_2", "Glimmer", matched(702, { originalTitle: "Night Of Glimmer" })),
        named("movie_3", "Quorble", matched(703, { originalTitle: "Quorble Goes West" })), named("movie_4", "Pebble", matched(704, { originalTitle: "The Pebble War", tmdbIdLocked: 704 })), named("movie_5", "Slate", matched(705, { originalTitle: "बिग बॉस Slate" })), named("movie_6", "Two Words", matched(706, { originalTitle: "The Two Words Of" })),
      ],
    },
    steps: [
      {
        do: "fixups", world: {
          [searchPath("movie", "Zorblat", "2017")]: hits(hit(711, "Zorblat", { release_date: "2018-01-01" })), [filmPath(711)]: film(711, "Zorblat"),
          [searchPath("movie", "Glimmer", "2019")]: hits(hit(702, "Glimmer")), [filmPath(702)]: film(702, "Glimmer"),
        },
      },
      { do: "fixups" },
    ],
  },
  {
    name: "one-word names TMDB has not", only: ["rematch-one-word-names"],
    cache: { vod_streams_1: [{ stream_id: 1, name: "Zorblat", stream_icon: "http://portal.invalid/1.jpg", genres_str: "Hindi Films", country: "India", plot: "The portal's." }], tmdb_movie_1: OLD_KEPT },
    tables: {
      content_meta: [named("movie_1", "Zorblat", matched(701, { originalTitle: "The Zorblat Orchard", year: "2017", rating: 5 })), named("movie_2", "Glimmer", matched(702, { originalTitle: "Night Of Glimmer" }))],
      content_genres: [tag("movie_1", "Crime")],
    },
    steps: [{ do: "fixups", fewer: true }, { do: "fixups" }],
  },
  {
    name: "links in progress", only: ["seal-progress-links", "seal-progress-links-2", "seal-progress-links-3"],
    tables: {
      user_progress: [
        { cmd: "http://cdn.invalid/a.mkv?h=1", position: 5 }, { position: 61, cmd: "ffmpeg http://cdn.invalid/b.ts", type: "series", "7": 1 }, { cmd: "/media/file_7.mpg" }, { note: "http://not-a-cmd.invalid" }, null, "http://text.invalid",
      ].map((meta, i) => ({ userId: 1, profileId: 1, mediaId: `movie_${i}`, progress: 0.5, completed: 0, meta: meta === null ? null : JSON.stringify(meta), createdAt: AT, updatedAt: AT })),
    },
    steps: [{ do: "fixups" }, { do: "fixups" }],
  },
  {
    name: "credits and descriptions", only: ["backfill-credits"],
    genres: [["movie", "1"], ["movie", "2"], ["movie", "*"], ["series", "1"]],
    cache: {
      vod_streams_1: [{ stream_id: 1, plot: "First." }, { stream_id: 2, plot: "-" }, { stream_id: 3, plot: "Of a matched one." }], vod_streams_2: [{ stream_id: 1, description: "Last." }, { stream_id: 6, plot: "Unused." }], series_list_1: [{ series_id: 1, plot: "No description available" }, { series_id: 2, plot: "A show's." }],
      tmdb_movie_3: { ...OLD_KEPT, tmdbId: 703, overview: "" }, tmdb_movie_4: { ...OLD_KEPT, tmdbId: 704 }, tmdb_movie_5: NONE, tmdb_tv_3: { ...OLD_KEPT, tmdbId: 603, director: null },
    },
    tables: {
      content_meta: [
        title("movie_1"), title("movie_2"), title("movie_3", { tmdbId: 703, source: "tmdb" }), title("movie_4", { tmdbId: 704, source: "tmdb", cast: "Mine", overview: "" }), title("movie_5", { tmdbId: 705, source: "tmdb" }), title("movie_6", { overview: "Here." }), title("movie_7", matched(707, { cast: "C", director: "D" })),
        title("series_1"), title("series_2", { overview: "" }), title("series_3", { tmdbId: 603, source: "tmdb" }),
      ],
    },
    steps: [{ do: "fixups" }, { do: "fixups" }],
  },
  {
    name: "years", only: ["fix-year-mismatches"],
    genres: [["movie", "1"], ["movie", "2"], ["series", "1"]],
    cache: {
      vod_streams_1: [
        { stream_id: 1, name: "Copper Moon 1973", year: "1973", stream_icon: "http://portal.invalid/1.jpg", genres_str: "Drama", plot: "The portal's." }, { stream_id: 2, year: "2009-05-01" }, { stream_id: 3, year: "", genres_str: "", genre: "Drama", country: "India", stream_icon: "http://portal.invalid/3.jpg" }, { stream_id: 6, year: 1981 }, { stream_id: 8 },
      ],
      vod_streams_2: [{ stream_id: 1, name: "Copper Moon 1973", releaseDate: "1974-01-01", cover: "http://portal.invalid/1b.jpg", description: "The other list's." }], series_list_1: [{ series_id: 1, releasedate: "about 1999" }],
      tmdb_movie_1: OLD_KEPT, tmdb_movie_3: OLD_KEPT, tmdb_movie_6: OLD_KEPT,
    },
    tables: {
      content_meta: [
        named("movie_1", "Copper Moon 1973", matched(801, { year: "2017", rating: 4, tagline: "Old", logo: "old" })), named("movie_2", "Live In Zorblat 2006", matched(802, { year: "2009" })), named("movie_3", "Nobody Knows 1981", matched(803, { year: "2001", cast: "Old" })), named("movie_4", "Glass Orchard 2018", matched(804)), named("movie_5", "Pinned 1950", matched(805, { tmdbIdLocked: 805 })),
        named("movie_6", "Refused 1982", matched(806, { year: "2011" })), named("movie_7", "Glass Orchard 1990", matched(807, { year: null })), named("series_1", "Lantern Bay 1999", matched(808, { year: "2015" })), named("movie_8", "Willow Gate 1960", matched(809, { year: "2015" })),
      ],
      content_genres: [tag("movie_3", "Crime")],
    },
    steps: [
      {
        do: "fixups", world: {
          [searchPath("movie", "Copper Moon", "1973")]: hits(hit(811, "Copper Moon", { release_date: "1973-01-01" })), [filmPath(811)]: film(811, "Copper Moon", { release_date: "1973-01-01", tagline: null, images: { backdrops: [], logos: [] } }),
          [searchPath("movie", "Refused 1982", "1982")]: { status: 422 }, [searchPath("movie", "Willow Gate", "1960")]: hits(hit(812, "Willow Gate", { release_date: "1961-01-01" })), [filmPath(812)]: film(812, "Willow Gate", { release_date: "1961-01-01" }),
        },
      },
      { do: "fixups" },
    ],
  },
  {
    name: "ratings and creators", only: ["backfill-ratings-creators"],
    tables: {
      content_meta: [
        title("movie_1", matched(901, { year: "2018" })), title("movie_2", matched(902, { year: "2021", rating: 5, ratingCount: 1, cast: "Mine", overview: null })), title("movie_3", matched(903, { rating: 5, imdbId: "tt3" })), title("movie_4", matched(904, { year: "2016", ratingsCheckedAt: AT })), title("movie_5", matched(404, { year: "2015" })),
        title("series_1", matched(905, { year: "2014", rating: 5, imdbId: "tt5" })), title("series_2", matched(906, { year: "2013", rating: 5, imdbId: "tt6", director: "Mine" })), title("movie_6", matched(907, { year: null, tmdbIdLocked: 907 })), title("movie_7", { year: "2030" }),
      ],
    },
    steps: [
      { do: "fixups", world: { [filmPath(901)]: film(901, "One"), [filmPath(902)]: film(902, "Two", { vote_count: 0, vote_average: 0, imdb_id: "" }), [showPath(905)]: show(905, "Five"), [filmPath(907)]: film(907, "Seven") } },
      { do: "fixups" },
    ],
  },
  {
    name: "details", only: ["backfill-details", "backfill-details-2"],
    tables: {
      content_meta: [
        title("movie_1", matched(901, { year: "2018", trailerKey: "old", tagline: "Old" })), title("movie_2", matched(902, { year: "2021", logo: "local-art:cmovie_2:logo:1", artLocked: "{\"logo\":\"l.png\"}" })), title("movie_3", matched(903, { detailsCheckedAt: AT })), title("movie_4", matched(404, { year: "2015" })),
        title("series_1", matched(905, { year: "2014" })), title("movie_5", matched(901, { year: "2018", isRepresentative: 0, groupKey: "g:movie_1", enrichedAt: "2026-11-01 08:00:00.000 +00:00" })),
      ],
    },
    steps: [
      { do: "fixups", world: { [filmPath(901)]: film(901, "One"), [filmPath(902)]: film(902, "Two", { videos: { results: [] } }), [showPath(905)]: show(905, "Five") } },
      { do: "fixups" },
    ],
  },
  {
    name: "unmatched titles", only: ["retry-unmatched"],
    cache: { tmdb_movie_1: NONE, tmdb_movie_2: NONE },
    tables: {
      content_meta: [
        named("movie_1", "Copper Moon 1973", { overview: "Mine.", poster: "mine" }), named("movie_2", "Willow Gate: The Return", { overview: "Mine." }), named("movie_3", "Plain Name"), named("series_1", "Lantern Bay : Season 3 to current", { year: "2015" }), named("movie_4", "Matched: Already", matched(5)),
      ],
      content_genres: [tag("movie_1", "Uncategorized"), tag("movie_2", "Uncategorized"), tag("series_1", "Crime")], content_countries: [tag("series_1", "India")],
    },
    steps: [
      {
        do: "fixups", world: {
          [searchPath("movie", "Copper Moon", "1973")]: hits(hit(811, "Copper Moon", { release_date: "1973-01-01" })), [filmPath(811)]: film(811, "Copper Moon", { release_date: "1973-01-01", genres: [], poster_path: null }),
          [searchPath("tv", "Lantern Bay", "2015")]: hits(showHit(600, "Lantern Bay")), [showPath(600)]: show(600, "Lantern Bay"),
        },
      },
      { do: "fixups" },
    ],
  },
  {
    name: "channels in front", only: ["reclean-channels"],
    cache: { tmdb_movie_1: NONE },
    tables: {
      content_meta: [
        named("movie_1", "Zee5 : Copper Moon", { overview: "Mine." }), named("movie_2", "Zee5 : Matched", matched(5)), named("movie_3", "Willow Gate Hindi 4K"), named("movie_4", "Plain"), named("movie_5", "Sony Liv : Already", matched(6, { trimmedName: "Already" })),
      ],
    },
    steps: [{ do: "fixups", world: { [searchPath("movie", "Copper Moon", "2019")]: hits(hit(811, "Copper Moon")), [filmPath(811)]: film(811, "Copper Moon") } }, { do: "fixups" }],
  },
  {
    name: "TMDB away, and back", only: ["retry-unmatched", "reclean-channels"],
    cache: { tmdb_movie_100: NONE },
    tables: { content_meta: [...Array.from({ length: 12 }, (_, i) => named(`movie_${100 + i}`, `Zee5 : Zorblat ${"ABCDEFGHIJKL"[i]}x: Part One`, { overview: "Mine.", poster: "mine" })), named("movie_200", "Willow Gate Hindi 4K")] },
    steps: [
      { do: "fixups", world: { "*": AWAY } },
      { do: "fixups", world: { "*": { status: 429 } } },
      { do: "fixups", world: Object.fromEntries(Array.from({ length: 12 }, (_, i) => `Zorblat ${"ABCDEFGHIJKL"[i]}x`).flatMap((name, i) => [[searchPath("movie", name), hits(hit(1000 + i, name))], [filmPath(1000 + i), film(1000 + i, name, { credits: null, videos: null, images: null, release_dates: null, keywords: null })]])) },
      { do: "fixups" },
    ],
  },
  {
    name: "a server of the time before steps had names", only: ["seal-progress-links", "seal-progress-links-2"], steps_done: [config("meta_fixup_steps", STEPS.filter((s) => !["retry-unmatched", "reclean-channels", "seal-progress-links", "seal-progress-links-2"].includes(s))), config("meta_fixup_generation", 2)],
    tables: { content_meta: [named("movie_1", "Zee5 : Copper Moon: Again")] },
    steps: [{ do: "fixups" }],
  },
  {
    name: "a new database", only: STEPS, steps_done: [], steps: [{ do: "fixups" }, { do: "fixups" }],
  },
  {
    name: "Fix match",
    cache: {
      vod_streams_1: [{ stream_id: 1, name: "The Moon Tamil", year: "2023", genres_str: "Tamil Films", country: "India", stream_icon: "http://portal.invalid/1.jpg", plot: "The portal's." }, { stream_id: 2, name: "The Moon Telugu", added: "1690000000" }],
      tmdb_movie_1: OLD_KEPT,
    },
    tables: {
      content_meta: [
        named("movie_1", "The Moon Tamil", matched(5, { groupKey: "movie:the moon:tmdb5", rating: 3, backdrop: "local-art:cmovie_1:backdrop:1", backdropHd: "local-art:cmovie_1:backdrop:1", artLocked: "{\"backdrop\":\"b.png\"}" })), named("movie_2", "The Moon Telugu", matched(5, { groupKey: "movie:the moon:tmdb5" })),
        named("movie_L3", "The Moon", matched(5, { groupKey: "movie:the moon:tmdb5", portalCategoryId: "local" })), named("movie_4", "Another", matched(5, { groupKey: "movie:another:tmdb5" })), named("series_5", "Lantern Bay", { groupKey: null }),
      ],
    },
    steps: [
      { do: "fix", id: "movie_2", tmdb: 1001, world: { [filmPath(1001)]: film(1001, "The Moon", { overview: "" }) } },
      { do: "fix", id: "movie_1", tmdb: 404 }, { do: "fix", id: "movie_1", tmdb: 1002, world: { "*": AWAY } }, { do: "fix", id: "movie_L3", tmdb: 1001 }, { do: "fix", id: "movie_99", tmdb: 1001 }, { do: "fix", id: "series_5", tmdb: 404 },
      { do: "fix", id: "series_5", tmdb: 600, world: { [showPath(600)]: show(600, "Lantern Bay") } },
      { do: "fix", id: "movie_1", tmdb: null, world: { [searchPath("movie", "The Moon", "2023")]: hits(hit(1003, "The Moon", { release_date: "2023-02-02" })), [filmPath(1003)]: film(1003, "The Moon", { release_date: "2023-02-02" }) } },
      { do: "fix", id: "series_5", tmdb: null },
    ],
  },
  {
    name: "unmatched titles on IMDb", isImdbOn: true,
    imdb: [{ id: 901, name: "Glass Orchard" }, { id: 902, name: "Copper Moon" }, { id: 903, name: "Willow Gate" }, { id: 904, name: "Amber Tide" }, { id: 905, name: "Slate Harbor", votes: 0, directors: ["Dee Rector"], cast: ["Ann Actor"] }],
    cache: { vod_streams_1: [{ stream_id: 15, director: "Dee Rector", actors: "Ann Actor" }], tmdb_movie_11: NONE },
    tables: {
      content_meta: [
        named("movie_10", "Not On Imdb"), named("movie_11", "Glass Orchard Hindi", { overview: "Mine.", poster: "mine" }), named("movie_12", "Copper Moon"), named("movie_13", "Willow Gate"), named("movie_14", "Amber Tide"), named("movie_15", "Slate Harbor", { year: null }), named("movie_16", "Matched", matched(5)), named("movie_L17", "Glass Orchard", { portalCategoryId: "local" }),
      ],
      content_genres: [tag("movie_11", "Uncategorized")],
    },
    steps: [
      { do: "unmatched", limit: 2, world: { [findPath("tt0000901")]: ok({ movie_results: [{ id: 500 }], tv_results: [] }), [filmPath(500)]: film(500, "Glass Orchard", { imdb_id: null }) } },
      { do: "unmatched", limit: 2, world: { [findPath("tt0000902")]: { status: 503 }, [searchPath("movie", "Willow Gate", "2019")]: hits(hit(540, "Willow Gate")), [filmPath(540)]: film(540, "Willow Gate") } },
      { do: "unmatched", limit: 5, world: { [findPath("tt0000905")]: ok({ movie_results: [{ id: 505 }] }), [filmPath(505)]: film(505, "Slate Harbor") } },
      { do: "unmatched", limit: 5 },
      { do: "index", builtAt: 1_790_000_009_000 },
      { do: "unmatched", limit: 5, world: { [findPath("tt0000902")]: ok({ movie_results: [{ id: 502 }] }), [filmPath(502)]: film(502, "Copper Moon") } },
    ],
  },
  {
    name: "matches IMDb corrects", isImdbOn: true,
    imdb: [
      { id: 901, name: "Glass Orchard", directors: ["Dee Rector"], cast: ["Ann Actor"] }, { id: 902, name: "Glass Orchard Two", directors: ["Oth Er"], cast: ["Some Body"] }, { id: 903, name: "Copper Moon", year: 1999 }, { id: 904, name: "Copper Moons", year: 2019 },
      { id: 905, name: "Willow Gate", year: 2018 }, { id: 906, name: "Killers Of Zorblat", year: 2019 }, { id: 907, name: "Willow Gate Forever", year: 2018, votes: 5 },
    ],
    cache: {
      vod_streams_1: [
        { stream_id: 10, director: "Dee Rector", actors: "Ann Actor", year: "2019" }, { stream_id: 11, director: "Dee Rector", cast: "Ann Actor" }, { stream_id: 12, year: "1999" }, { stream_id: 13, year: 2018 }, { stream_id: 14, director: "Dee Rector" }, { stream_id: 15 }, { stream_id: 16, year: "1999" }, { stream_id: 17, year: "2018" }, { stream_id: 18, director: "Dee Rector", year: "2019" },
      ],
      tmdb_movie_10: OLD_KEPT, tmdb_movie_18: OLD_KEPT,
    },
    tables: {
      content_meta: [
        named("movie_10", "Glass Orchard", matched(1, { imdbId: "tt0000902", rating: 2, tagline: "Old" })), named("movie_11", "Glass Orchard", matched(2, { imdbId: "tt0000901" })), named("movie_12", "Copper Moon", matched(3, { imdbId: "tt0000904" })), named("movie_13", "Willow Gate", matched(4, { imdbId: "tt0000906" })), named("movie_14", "Glass Orchard", matched(5, { imdbId: "tt0000999" })),
        named("movie_15", "Glass Orchard", matched(6, { imdbId: "tt0000902" })), named("movie_16", "Copper Moon", matched(7, { imdbId: "tt0000904", tmdbIdLocked: 7 })), named("movie_17", "Willow Gate", matched(8, { imdbId: "tt0000907" })), named("movie_18", "Glass Orchard", matched(9, { imdbId: "tt0000902" })),
      ],
    },
    steps: [
      {
        do: "verify", limit: 6, world: {
          [findPath("tt0000901")]: ok({ movie_results: [{ id: 500 }] }), [filmPath(500)]: film(500, "Glass Orchard", { imdb_id: "tt0000901" }), [findPath("tt0000903")]: ok({ movie_results: [{ id: 503 }] }), [filmPath(503)]: film(503, "Copper Moon", { imdb_id: null, release_date: "1999-01-01", genres: [], overview: "" }),
          [findPath("tt0000905")]: ok({ movie_results: [{ id: 505 }] }), [filmPath(505)]: film(505, "Willow Gate", { imdb_id: "tt0000905", release_date: "2018-01-01" }),
        },
      },
      { do: "verify", limit: 6, world: { [findPath("tt0000901")]: ok({ movie_results: [{ id: 500 }] }), [filmPath(500)]: film(500, "Glass Orchard", { imdb_id: "tt0000777" }) } },
      { do: "verify", limit: 6 },
      { do: "index", builtAt: 1_790_000_009_000 },
      { do: "verify", limit: 3 },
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
  const { runFixups, isRecleaning } = (globalThis as any).__enrich;
  const { loadTitleMerges } = await import("../../../src/content/titleMerges");
  const { xtreamCache, clearXtreamMem, decodeCacheValue } = await import("../../../src/services/xtreamCache");
  const { imdbKey, personHash } = await import("../../../src/content/imdbIndex");
  const { Genre } = await import("../../../src/models/Genre");
  const { viewersReady } = await import("../../../src/content/viewers");
  await viewersReady();

  const sqlite3 = ((await import("sqlite3")) as any).default;
  const open = (file: string) => new Promise<any>((yes, no) => { const db = new sqlite3.Database(file, (e: any) => (e ? no(e) : yes(db))); });
  const raw = await open(databasePath);
  raw.configure("busyTimeout", 5000);
  const q = (sql: string, args: any[] = []) => new Promise<Row[]>((yes, no) => raw.all(sql, args, (e: any, rows: Row[]) => (e ? no(e) : yes(rows))));
  await q("PRAGMA foreign_keys=OFF");
  const insert = (table: string, row: Row) => q(`INSERT INTO \`${table}\` (${Object.keys(row).map((c) => `\`${c}\``).join(", ")}) VALUES (${Object.keys(row).map(() => "?").join(", ")})`, Object.values(row));

  const inIndex = async (sql: string) => {
    const db = await open(path.join(folder, "imdb.db"));
    await new Promise<void>((yes, no) => db.exec(sql, (e: any) => (e ? no(e) : yes())));
    await new Promise<void>((yes) => db.close(() => yes()));
  };
  const builtAt = (at: number) => `INSERT OR REPLACE INTO meta VALUES ('builtAt', '${at}');`;
  const indexOf = (titles: ImdbTitle[]) => {
    const tables = "CREATE TABLE IF NOT EXISTS titles (id INTEGER PRIMARY KEY, kind INTEGER NOT NULL, year INTEGER NOT NULL, endYear INTEGER NOT NULL, votes INTEGER NOT NULL, rating INTEGER NOT NULL); CREATE TABLE IF NOT EXISTS names (key TEXT NOT NULL, id INTEGER NOT NULL, own INTEGER NOT NULL); CREATE TABLE IF NOT EXISTS credits (id INTEGER PRIMARY KEY, d BLOB NOT NULL); CREATE TABLE IF NOT EXISTS meta (k TEXT PRIMARY KEY, v TEXT); DELETE FROM titles; DELETE FROM names; DELETE FROM credits;";
    const rows = titles.map((t) => {
      const people = [(t.directors ?? []).length, ...(t.directors ?? []).map(personHash), ...(t.cast ?? []).map(personHash)];
      const credits = people.length > 1 ? ` INSERT INTO credits VALUES (${t.id}, X'${Buffer.from(Int32Array.from(people).buffer).toString("hex")}');` : "";
      return `INSERT INTO titles VALUES (${t.id}, ${t.kind ?? 1}, ${t.year ?? 2019}, 0, ${t.votes ?? 500}, 0); INSERT INTO names VALUES ('${imdbKey(t.name)}', ${t.id}, ${t.own ?? 1});${credits}`;
    });
    return `${tables} ${rows.join(" ")} ${builtAt(1_790_000_000_000)}`;
  };

  const dump = async () => {
    const out: Record<string, Row[]> = {};
    for (const [t, order] of Object.entries(TABLES)) {
      const rows = (await q(`SELECT * FROM \`${t}\` ORDER BY ${order}`)).map((r) => Object.fromEntries(Object.entries(r).filter(([k, v]) => v !== null && !(k === "id" && t.startsWith("content_") && t !== "content_meta"))));
      out[t] = rows.filter((r) => t !== "system_config" || (!String(r.key).startsWith("setting:") && !/^(content_sweep|profile)/.test(r.key)));
    }
    out.xtream_cache = [];
    for (const r of await q("SELECT * FROM xtream_cache ORDER BY key")) out.xtream_cache.push({ key: r.key, value: await decodeCacheValue(r.value), expiresAt: r.expiresAt });
    return out;
  };

  async function take(step: Step): Promise<any> {
    switch (step.do) {
      case "fixups": await runFixups(); return undefined;
      case "words":
        me.recleanForWords(step.words);
        while (isRecleaning()) await new Promise((r) => setImmediate(r));
        return undefined;
      case "fix": try { return await me.fixPortalMatch(step.id, step.tmdb); } catch (e: any) { return { error: e.message }; }
      case "unmatched": return await me.imdbRetryUnmatched(step.limit);
      case "verify": return await me.imdbCorrectMatches(step.limit);
      case "index": step.sql = builtAt(step.builtAt); await inIndex(step.sql); return undefined;
      default: throw new Error(step.do);
    }
  }

  const out: any[] = [];
  for (const s of SCENARIOS) {
    for (const t of [...Object.keys(TABLES), "xtream_cache", "sqlite_sequence"]) await q(`DELETE FROM \`${t}\``);
    clearXtreamMem();
    clock = START;
    await Genre.destroy({ where: {} });
    for (const [k, v] of Object.entries({ tmdbToken: "made-up", imdbMatching: !!s.isImdbOn })) await saveSetting(k, v);
    for (const [type, id, name] of s.genres ?? []) await Genre.create({ id: `1_${type}_${id}`, title: name ?? id, type, profileId: 1 } as any);
    const done = s.steps_done ?? (s.only ? [config("meta_fixup_steps", STEPS.filter((name) => !s.only!.includes(name)))] : []);
    for (const row of done) await insert("system_config", row);
    // Both programs walk the titles as they are stored, and the test stores them as `before` has them: by id.
    const byId = (rows: Row[]) => [...rows].sort((a, b) => (a.id < b.id ? -1 : 1));
    for (const [t, rows] of Object.entries(s.tables ?? {})) for (const r of t === "content_meta" ? byId(rows) : rows) await insert(t, r);
    for (const [k, v] of Object.entries(s.cache ?? {})) await xtreamCache.set(k, v);
    await loadTitleMerges();
    let imdb: string | undefined;
    if (s.imdb) await inIndex(imdb = indexOf(s.imdb));
    let known = await dump();
    const recorded: any = { name: s.name, ...(imdb ? { imdb } : {}), given: { genres: await q("SELECT * FROM genres") }, before: known, steps: [] };
    for (const [i, step] of s.steps.entries()) {
      clock += 61_007;
      begun = clock;
      asks = [];
      world = step.world ?? {};
      const answer = await take(step);
      await me.recomputeRepresentatives();
      const { world: _, builtAt: __, ...told } = step;
      const now = await dump();
      const after = Object.fromEntries(Object.entries(now).filter(([t, rows]) => JSON.stringify(rows) !== JSON.stringify(known[t])));
      recorded.steps.push({ ...told, ...(i === 0 && s.only ? { only: s.only } : {}), now: begun, asks, ...(answer !== undefined ? { answer } : {}), after });
      known = now;
    }
    out.push(recorded);
  }
  if (!out.some((s) => s.steps[0].asks.length)) throw new Error("the stand-in was not asked");
  const file = path.join(here, "enrich-fixups.json");
  fs.writeFileSync(file, JSON.stringify({ sealedWith: SECRET, scenarios: out }) + "\n");
  console.log(`enrich-fixups.json: ${out.length} scenarios, ${out.reduce((n, s) => n + s.steps.length, 0)} steps, ${out.reduce((n, s) => n + s.steps.reduce((m: number, x: any) => m + x.asks.length, 0), 0)} questions, ${fs.statSync(file).size} bytes`);
  for (const s of out) for (const x of s.steps) console.log(`  ${s.name}: ${x.do} asked ${x.asks.length}, changed ${Object.keys(x.after).join(" ") || "nothing"}${x.answer !== undefined ? ` -> ${JSON.stringify(x.answer)}` : ""}`);
}

main().then(() => process.exit(0), (e) => { console.error(e); process.exit(1); });
