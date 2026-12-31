// Writes rust/tests/cases/title-open-{stalker,xtream,m3u}.json: titles of the provider opened through
// Node's own routes (GET /api/v2/movies and /api/v2/series with a movieId, season parts merged), for
// rust/crates/play/src/title_open.rs. The provider clients are the real ones; what they ask a portal or TMDB is
// answered here (an axios adapter; the playlist is a data: link). Every name is invented.
//
// `tables` is the database all scenarios start from, a scenario's own rows come on top. A step:
//   sql      changes before it (a hidden title, a kept answer that ran out, what Node removed)
//   restart  Rust forgets what it remembered (Node does not: the answers must still be the same)
//   asked    what Node asked of the provider's client, [op, args, {ok: JSON text} | {failed} | "down"],
//            as provider_door.rs names it. Rust may ask less, never more, and nothing else
//   gone     what Rust tells Node of a title that is gone: its first page was empty and, on a portal, that
//            of every category too. Node hides such a title and keeps its progress, which is checked here
//   slot     (a scenario's) the active profile's id range
//   kept     the detail answers kept afterwards, by key, as the MD5 of the row
//   node     left to Node, with the reason; no answer is recorded
// Seals are recorded opened ("SEALED http://..."), signatures as SIGNED: both differ per run.
// xtream_cache's `key` is written as `name` (the secrets scan takes a "key" for one).
// Run: node scripts/in-temp.mjs rust/tests/cases/gen-title-open.ts [--show]
import axios, { AxiosError } from "axios";
import crypto from "crypto";
import fs from "fs";
import os from "os";
import path from "path";

process.env.SQLITE_DB_PATH = fs.mkdtempSync(path.join(os.tmpdir(), "pc-gen-title-open-"));
process.env.JWT_SECRET = crypto.randomBytes(24).toString("hex");
process.env.TMDB_API_READ_TOKEN = crypto.randomBytes(12).toString("hex");
process.env.LOG_LEVEL = "fatal";
for (const name of ["PORTALCAST_FRONT_TOKEN", "API_RETRIES", "API_TIMEOUT"]) delete process.env[name];
const here = path.dirname(new URL(import.meta.url).pathname.replace(/^\/([A-Za-z]:)/, "$1"));

type Row = Record<string, any>;
const AT = "2026-01-02 10:00:00.000 +00:00";
const LATER = "2099-01-02 10:00:00.000 +00:00";
const TMDB = "https://image.tmdb.org/t/p";
const HOME = "http://tv.example.invalid:3000";
const AWAY = "https://play.example.invalid";
const SPAN = 2 ** 48;
const range = (n: number, from = 1) => Array.from({ length: n }, (_, i) => i + from);

// ---- the stand-in portal ---------------------------------------------------------------------
class Refused { constructor(readonly status: number | null) {} }
let portal: (query: Row) => unknown = () => { throw new Refused(500); };
const seasonsAsked: [number, number][] = [];
const TMDB_SEASONS: Record<string, unknown> = {};
const TMDB_COUNTS: Record<string, number> = {};

axios.defaults.adapter = async (config: any) => {
  const url = new URL(config.url);
  const answer = (status: number, data: unknown) => {
    const response = { data, status, statusText: "", headers: {}, config, request: {} } as any;
    if (config.validateStatus && !config.validateStatus(status)) throw new AxiosError(`Request failed with status code ${status}`, "ERR_BAD_RESPONSE", config, {}, response);
    return response;
  };
  if (url.hostname === "api.themoviedb.org") {
    const season = /\/tv\/(\d+)\/season\/(\d+)$/.exec(url.pathname);
    if (season) {
      seasonsAsked.push([Number(season[1]), Number(season[2])]);
      const episodes = TMDB_SEASONS[`${season[1]}_${season[2]}`];
      return episodes ? answer(200, { episodes }) : answer(404, {});
    }
    const show = /\/tv\/(\d+)$/.exec(url.pathname);
    return show && TMDB_COUNTS[show[1]] ? answer(200, { number_of_seasons: TMDB_COUNTS[show[1]] }) : answer(404, {});
  }
  if (url.hostname !== "portal.invalid") throw new Error(`asked ${url.hostname}`);
  try {
    // A copy, as a parsed answer is.
    return answer(200, JSON.parse(JSON.stringify(portal({ ...Object.fromEntries(url.searchParams), ...config.params }))));
  } catch (e) {
    if (!(e instanceof Refused)) throw e;
    if (e.status === null) throw new AxiosError("connect ECONNREFUSED", "ECONNREFUSED", config);
    return answer(e.status, "no");
  }
};

// ---- titles ----------------------------------------------------------------------------------
const meta = (id: string, more: Row = {}): Row => ({ id, type: id.split("_")[0], name: "x", isRepresentative: 1, portalCategoryId: id.startsWith("movie") ? "10" : "20", source: "tmdb", enrichedAt: AT, createdAt: AT, updatedAt: AT, ...more });
const poster = (n: string | number) => `${TMDB}/w500/poster${n}x.jpg`;
const METAS: Row[] = [
  meta("movie_101", { name: "Copper Orchard (2019) 4K", year: "2019", tmdbId: 9101, groupKey: "movie:tmdb:9101", poster: poster(101), backdrop: `${TMDB}/w1280/back101.jpg`, backdropHd: `${TMDB}/original/back101hd.jpg`, overview: "An orchard of copper trees.", cast: "Ada Invented, Bo Madeup", director: "Cy Notreal", trailerKey: "trailer101", imdbId: "tt9000101", imdbRating: 7.25, imdbVotes: 900, rating: 6.4, ratingCount: 80, rtRating: "88%", metascore: 71 }),
  meta("movie_102", { name: "Paper Comet - Hindi", year: "2021", tmdbId: 9102, groupKey: "movie:tmdb:9102", poster: "http://art.example.invalid/comet.jpg", overview: "A comet of paper.", rating: 5.5, ratingCount: 40 }),
  // The files of 102 have these ids; another title's details must not show on them.
  meta("movie_5021", { name: "Another Film", tmdbId: 9999, groupKey: "movie:tmdb:9999", poster: poster(9999), overview: "WRONG", imdbRating: 1.1, imdbVotes: 5000 }),
  meta("movie_103", { name: "Unmatched Reel", groupKey: "movie:unmatched reel" }),
  meta("movie_104", { name: "Vanished Reel", groupKey: "movie:vanished", tmdbId: 9104 }),
  meta("movie_105", { name: "Vanished On Retry", groupKey: "movie:vanished2", tmdbId: 9105 }),
  meta("movie_106", { name: "Refusing Reel", groupKey: "movie:refusing", tmdbId: 9106 }),
  meta("movie_107", { name: "Hidden Shelf", groupKey: "movie:hidden shelf", portalCategoryId: "12" }),
  meta("movie_108", { name: "Two Shelves", groupKey: "movie:two shelves", portalCategoryId: "11" }),
  meta("movie_109", { name: "Told Wrong Shelf", groupKey: "movie:told wrong", portalCategoryId: "10" }),
  meta(`movie_${SPAN + 101}`, { name: "Second Home Reel", tmdbId: 9201, groupKey: "movie:tmdb:9201", poster: poster(9201), overview: "Of the second profile.", rating: 8.05, ratingCount: 12 }),
  meta(`series_${SPAN + 201}`, { name: "Second Home Show", tmdbId: 8201, groupKey: "series:tmdb:8201" }),
  meta("series_201", { name: "Glass Meridian", year: "2018", tmdbId: 8101, groupKey: "series:tmdb:8101", poster: poster(201), overview: "Glass and time." }),
  meta("series_202", { name: "Tin Parade 2016", groupKey: "series:tmdb:8102", isRepresentative: 0 }),
  meta("series_2020", { name: "Tin Parade", tmdbId: 8102, groupKey: "series:tmdb:8102" }),
  meta("series_203", { name: "Long Runner", tmdbId: 8103, groupKey: "series:tmdb:8103" }),
  meta("series_204", { name: "Vanished Show", tmdbId: 8104, groupKey: "series:vanished" }),
  meta("series_205", { name: "Unmatched Show", groupKey: "series:unmatched show" }),
  meta("series_206", { name: "Refusing Show", tmdbId: 8106, groupKey: "series:refusing" }),
  // Season details of the same id, which a season must not be mistaken for... but Node looks them up.
  meta("series_5611", { name: "Id Twin", tmdbId: 8999, groupKey: "series:tmdb:8999", overview: "Twin." }),
  // One show in parts: two copies of season 7, another season, another language, a hidden part.
  meta("series_301", { name: "Quiet Harbour S07", tmdbId: 8301, groupKey: "series:quiet harbour", isRepresentative: 0 }),
  meta("series_302", { name: "Quiet Harbour Season 7 HD", tmdbId: 8301, groupKey: "series:quiet harbour" }),
  meta("series_303", { name: "Quiet Harbour : Season 6", tmdbId: 8301, groupKey: "series:quiet harbour", isRepresentative: 0 }),
  meta("series_304", { name: "Quiet Harbour S05 - Tamil", tmdbId: 8301, groupKey: "series:quiet harbour", isRepresentative: 0, portalCategoryId: "21" }),
  meta("series_305", { name: "Quiet Harbour S04", tmdbId: 8301, groupKey: "series:quiet harbour", isRepresentative: 0 }),
  meta("series_306", { name: "Quiet Harbour S03", tmdbId: 8301, groupKey: "series:quiet harbour", isRepresentative: 0, portalCategoryId: "local" }),
  // One part alone, named after its season.
  meta("series_311", { name: "Lone Lantern Season 03", tmdbId: 8311, groupKey: "series:lone lantern" }),
  // A range that starts below its first season: TMDB's count decides.
  meta("series_321", { name: "Far Shore : Season 04 To Current", tmdbId: 8321, groupKey: "series:far shore" }),
  meta("series_331", { name: "Near Shore : Season 04 To Current", groupKey: "series:near shore" }),
  meta("series_332", { name: "Near Shore : Season 1 to 3", groupKey: "series:near shore", isRepresentative: 0 }),
  // Parts the portal has no more, or does not answer for.
  meta("series_341", { name: "Empty Pier S01", tmdbId: 8341, groupKey: "series:empty pier" }),
  meta("series_342", { name: "Empty Pier S02", tmdbId: 8341, groupKey: "series:empty pier", isRepresentative: 0 }),
  meta("series_351", { name: "Broken Pier S01", tmdbId: 8351, groupKey: "series:broken pier" }),
  meta("series_352", { name: "Broken Pier S02", tmdbId: 8351, groupKey: "series:broken pier", isRepresentative: 0 }),
];
const listMovie = (id: number, name: string, category = "10") => ({ num: id, name, stream_type: "movie", stream_id: id, stream_icon: "", added: "1700000000", category_id: category });
const listShow = (id: number, name: string, category = "20") => ({ num: id, name, series_id: id, cover: "", category_id: category });
const LISTS: Record<string, unknown[]> = {
  vod_streams_10: [listMovie(101, "Copper Orchard"), listMovie(102, "Paper Comet"), listMovie(103, "Unmatched Reel"), listMovie(104, "Vanished Reel"), listMovie(105, "Vanished On Retry")],
  vod_streams_11: [listMovie(108, "Two Shelves", "11"), listMovie(109, "Told Wrong Shelf", "11"), listMovie(105, "Vanished On Retry", "11")],
  vod_streams_12: [listMovie(107, "Hidden Shelf \"stream_id\":999,", "12"), listMovie(108, "Two Shelves", "12")],
  series_list_20: [201, 202, 203, 204, 205, 301, 302, 303, 311].map((id) => listShow(id, `Show ${id}`)),
  series_list_21: [304, 201].map((id) => listShow(id, `Show ${id}`, "21")),
  [`vod_streams_${SPAN + 10}`]: [listMovie(SPAN + 101, "Second Home Reel", String(SPAN + 10))],
  [`series_list_${SPAN + 20}`]: [listShow(SPAN + 201, "Second Home Show", String(SPAN + 20))],
};
const told = (number: number, more: Row = {}) => ({ number, name: `Told ${number}`, overview: `Overview ${number}`, still: `${TMDB}/w400/still${number}x.jpg`, runtime: 40 + number, airDate: `2018-01-${String(number).padStart(2, "0")}`, ...more });
const stored: Record<string, unknown> = {
  tmdb_tv_season_8101_1: [told(1), told(2, { still: null, overview: null }), told(3, { name: "Episode 3" }), told(4, { runtime: null })],
  tmdb_tv_season_8102_2: range(5).map((n) => told(n)),
  tmdb_tv_season_8103_1: { _none: true },
  tmdb_tv_season_8301_7: range(20).map((n) => told(n)),
  tmdb_tv_season_8301_6: [],
  tmdb_tv_season_8311_3: range(3).map((n) => told(n, { name: `Lantern ${n}` })),
  tmdb_tv_season_8201_1: range(3).map((n) => told(n)),
};
const asTmdb = (number: number) => ({ episode_number: number, name: `Fetched ${number}`, overview: `Fetched overview ${number}`, still_path: `/fetched${number}.jpg`, runtime: 50, air_date: "2020-02-02" });
Object.assign(TMDB_SEASONS, { "8101_2": range(3).map(asTmdb), "8102_1": [], "8301_4": range(2).map(asTmdb) });
Object.assign(TMDB_COUNTS, { 8321: 7 });

const GENRES = [["1_movie_10", "Hindi Films", "movie", 1], ["1_movie_11", "World", "movie", 1], ["1_movie_12", "Kept Back", "movie", 1], ["1_series_*", "All", "series", 1], ["1_series_20", "Shows", "series", 1], ["1_series_21", "Tamil Shows", "series", 1], [`2_movie_${SPAN + 10}`, "Films", "movie", 2], [`2_series_${SPAN + 20}`, "Shows", "series", 2]];
const MEDIA = [[1, "episode", "7001", 1920, 800], [1, "episode", "7003", 1280, 720], [1, "movie", "101", 3840, 2160], [2, "episode", String(SPAN + 7001), 720, 480], [1, "episode", "8801", 1920, 1080], [1, "episode", "1", 640, 360]];

// ---- requests --------------------------------------------------------------------------------
interface Ask { url: string; origin?: string; user?: number; sql?: string; restart?: boolean; node?: string; counts?: number; portal?: Row }
interface Scenario { name: string; profile?: number; native?: boolean; steps: Ask[] }
const M = (q: string, more: Partial<Ask> = {}): Ask => ({ url: `/api/v2/movies?${q}`, ...more });
const S = (q: string, more: Partial<Ask> = {}): Ask => ({ url: `/api/v2/series?${q}`, ...more });
const away = { origin: AWAY };
const forget = { restart: true };

/** Every way both apps, old and new, ask for a season list and a season. */
const wholeShow = (id: number | string, season: number | string, episode: number | string): Ask[] => [
  S(`movieId=${id}&category=*`), S(`movieId=${id}&category=*`, away), S(`category=*&movieId=${id}&seasonId=${season}&page=1&pageAtaTime=1`), S(`category=20&movieId=${id}&seasonId=${season}&page=1&pageAtaTime=1`, away),
  S(`category=*&movieId=${id}&seasonId=${season}`, forget), S(`category=*&movieId=${id}&seasonId=${season}&page=2`), S(`category=*&movieId=${id}&seasonId=${season}&seasonNumber=2`),
  M(`category=*&movieId=${id}&seasonId=${season}&episodeId=${episode}&pageAtaTime=1`), S(`category=*&movieId=${id}&seasonId=${season}&episodeId=${episode}`, away),
];

// ---- Stalker ---------------------------------------------------------------------------------
const file = (id: number, name: string, more: Row = {}): Row => ({ id: String(id), name, cmd: `/media/file_${id}.mpg`, quality: "5", ...more });
const FILES: Record<string, Row[]> = {
  101: [file(5011, "Copper Orchard 2160p", { category_id: "10", description: "", actors: "", year: "2019-05-01", screenshot_uri: "http://portal.invalid/shots/101.jpg", stream_icon: "http://portal.invalid/i/101.png", direct_source: "http://portal.invalid/direct/101", rating: 6.50, is_series: 0 })],
  102: [file(5021, "Paper Comet - Hindi 1080p", { cmd: "ffmpeg http://cdn.invalid/m/5021.mkv?h=abc", cover: "http://portal.invalid/c/5021.jpg", description: "The portal's own", director: "-" }), file(5022, "Paper Comet - Tamil", { cmd: `${HOME}/api/proxy?u=1`, cover: "", actors: "Di Fictive" }), file(5023, "Paper Comet CAM", { cmd: "http://cdn.invalid/m/5023.mkv", cover: null, name: "", title: "Paper Comet (2021)", series_number: "0" }), file(5024, "Paper Comet", { cmd: null, is_episode: 1, "7": "a number for a name" })],
  103: [file(5031, "Unmatched Reel", { screenshot_uri: "/misc/shots/5031.jpg", backdrop_path: "", description: "Portal text" })],
  107: [file(5071, "Hidden Shelf")], 108: [file(5081, "Two Shelves")], 109: [file(5091, "Told Wrong Shelf", { description: "No description available" })], 110: [file(5101, "On No Shelf")],
  120: [file(5201, "Odd Picture", { screenshot_uri: "http://portal.invalid/café.jpg" })],
};
const season = (id: string, n: number | string, more: Row = {}): Row => ({ id, video_id: "0", season_number: String(n), season_name: `Season ${n}`, name: `Season ${n}. A Show : Season ${n}`, is_season: true, screenshot_uri: "", cmd: "/media/x.mpg", ...more });
const SEASONS: Record<string, Row[]> = {
  201: [season("5602", 2), season("5601", 1, { description: "The first", stream_icon: "http://portal.invalid/s1.png" }), season("5600", 0, { name: "Specials", season_name: "Specials" })],
  202: [season("5611", 2, { season_number: undefined }), season("5612", 1)],
  203: [season("5621", 1, { season_number: null, name: "24" })],
  205: [season("5641", 1)],
  301: [season("1", 1, { name: "Season 1. Quiet Harbour S07" })], 302: [season("7070", 7)], 303: [season("6060", 6), season("6050", 5)], 304: [season("5050", 5)], 305: [season("4040", 1)],
  311: [season("3131", 1)],
  321: range(7).reverse().map((n) => season(String(3210 + n), n)),
  331: range(3).reverse().map((n) => season(String(3310 + n), n)), 332: range(3).map((n) => season(String(3320 + n), n)),
  341: [], 342: [], 352: [season("3521", 2)],
};
const episode = (id: number | string, n: number, name = `Episode ${n}`, more: Row = {}): Row => ({ id: String(id), series_number: String(n), name, screenshot_uri: "http://portal.invalid/shots/show.jpg", cmd: `/media/file_${id}.mpg`, ...more });
const EPISODES: Record<string, Row[]> = {
  "201|5601": [episode(7001, 1, "Episode 1. The First Door"), episode(7002, 2, "Episode 2. Glass Meridian: Season 1", { description: " ", time: "0" }), episode(7003, 3, "Episode 3. 12-07-2020", { title: "Episode 3", time: "44", description: "Own text", air_date: "2017-01-01" }), episode(7004, 4, "S01E04", { cover: "http://portal.invalid/c/7004.jpg", cmd: "http://cdn.invalid/e/7004.mkv" }), episode(7005, 9, "Episode 9. Not On TMDB")],
  "201|5602": [episode(7011, 1), episode(7012, 2), episode(7013, 3, "Episode 3. Own Name")],
  "201|5600": [episode(7021, 1, "Episode 1. Making Of"), episode(7022, 0, "Trailer")],
  "202|5611": range(4).map((n) => episode(7100 + n, n, `Episode ${n}. The Tin Parade`)), "202|5612": [episode(7110, 1)],
  "203|5621": range(31).map((n) => episode(7200 + n, n)),
  "205|5641": [episode(7401, 1, "Season 1"), episode(7402, 2, "2. Two")],
  "301|1": [episode(8001, 27, "Episode 27. And the Winner"), episode(8002, 26, "Episode 26"), episode(8003, 3, "Episode 3. A Real Title")],
  "302|7070": [...range(16).reverse().map((n) => episode(8100 + n, n)), episode(8199, 0, "Extra")],
  "303|6060": [episode(8301, 1), episode(8302, 2)], "303|6050": [episode(8311, 1)], "304|5050": [episode(8401, 1)], "305|4040": [episode(8801, 1), episode(8802, 2)],
  "311|3131": range(3).map((n) => episode(8500 + n, n)), "331|3311": [episode(8601, 1)], "332|3321": [episode(8611, 1)],
};
const LINKS: Record<string, unknown> = { 7001: "ffrt http://cdn.invalid/e/7001.mkv?h=1", 7002: "", 7004: new Refused(500), 8001: "ffmpeg http://cdn.invalid/e/8001.mkv", 8103: "/media/relative.mpg", 8301: null };

function stalker(over: Row): (q: Row) => unknown {
  return (q) => {
    if (q.action === "handshake") return { js: { token: crypto.randomBytes(8).toString("hex"), random: "r" } };
    if (q.action === "get_profile") return { js: { id: 1, status: 0 } };
    if (q.action === "create_link") {
      const id = /(\d+)\.mpg$/.exec(q.cmd)?.[1] ?? "";
      const link = id in LINKS ? LINKS[id] : `ffrt http://cdn.invalid/e/${id}.mkv?h=2`;
      if (link instanceof Refused) throw link;
      return link === null ? { js: false } : { js: { id: "0", cmd: link } };
    }
    if (q.action !== "get_ordered_list") return { js: [] };
    const text = (v: unknown) => (v === undefined || v === "" || String(v) === "0" ? "" : String(v));
    const movie = text(q.movie_id), inSeason = text(q.season_id), one = text(q.episode_id);
    if (movie in over) {
      const o = over[movie];
      if (o instanceof Refused) throw o;
      return typeof o === "function" ? o(q) : o;
    }
    const page = (all: Row[]) => ({ js: { total_items: String(all.length), max_page_items: 14, selected_item: 0, cur_page: 0, data: all.slice((Number(q.p) - 1) * 14, Number(q.p) * 14) } });
    if (inSeason) {
      const all = EPISODES[`${movie}|${inSeason}`] ?? [];
      return page(one ? all.filter((e) => e.id === one) : all);
    }
    return page(SEASONS[movie] ?? FILES[movie] ?? []);
  };
}

const progress = (user: number, media: string, catalogId: string) => `INSERT INTO user_progress (userId, profileId, mediaId, progress, completed, meta, createdAt, updatedAt) VALUES (${user}, 1, '${media}', ${user * 60}, 0, '${JSON.stringify({ catalogId })}', '${AT}', '${AT}');`;
const runOut = "UPDATE content_cache SET expiresAt = '2020-01-01 00:00:00.000 +00:00';";
const keptRow = (key: string, response: unknown, until = LATER, profile = 1) => `INSERT INTO content_cache (cacheKey, profileId, response, expiresAt, createdAt, updatedAt) VALUES ('${key}', ${profile}, '${JSON.stringify(response).replace(/'/g, "''")}', '${until}', '${AT}', '${AT}');`;
const answerOf = (data: Row[], more: Row = {}) => ({ success: true, page: 1, pageAtaTime: 1, total_items: data.length, actual_length: 14, total_loaded: data.length, data, errors: false, isPortal: true, ...more });

/** A portal that has a title only in one category; `else_`: what it says in every category. */
const only = (category: string, data: Row[], else_?: unknown) => (q: Row) => {
  if (q.category === "*" && else_ !== undefined) { if (else_ instanceof Refused) throw else_; return else_; }
  return { js: { total_items: q.category === category ? data.length : 0, max_page_items: 14, data: q.category === category ? data : [] } };
};

const STALKER: Scenario[] = [
  { name: "a movie with one file", steps: [M("category=10&movieId=101"), M("category=10&movieId=101"), M("category=*&movieId=101&pageAtaTime=1", away), M("movieId=101&seasonId=0&episodeId=0"), M("movieId=101&seasonId=&episodeId=&search=&page=1", { user: 2 }), M("category=10&movieId=101", { sql: runOut })] },
  { name: "several files", steps: [M("category=*&movieId=102"), M("category=*&movieId=102", away), M("category=*&movieId=102", { ...away, ...forget }), M("category=*&movieId=102&page=2")] },
  { name: "no match, and shelves", steps: [M("category=*&movieId=103"), M("category=*&movieId=107"), M("category=*&movieId=108"), M("category=*&movieId=109"), M("category=*&movieId=110"), M("movieId=103&category=10&sort=alphabetic&page=2"), M("movieId=110&seasonId=0", { sql: runOut }), M("movieId=103&category=vcat_7", { sql: runOut }), M("movieId=108&category=*", { sql: `${runOut} UPDATE content_meta SET portalCategoryId = '12' WHERE id = 'movie_108';` })] },
  { name: "gone", steps: [M("category=99&movieId=105", { sql: progress(1, "105", "movie_105") + progress(2, "movie_105", "movie_105") + progress(2, "101", "movie_101") }), M("category=*&movieId=105"), M("category=*&movieId=104", { user: 2 }), M("category=*&movieId=104"), S("category=*&movieId=204"), S("category=20&movieId=204&seasonId=5"), M("category=10&movieId=104&seasonId=0"), S("category=20&movieId=204&seasonId=5&episodeId=6")] },
  { name: "a portal that fails", steps: [M("category=10&movieId=106", { portal: { 106: new Refused(500) } }), M("category=10&movieId=106", { portal: { 106: new Refused(null) } }), S("category=20&movieId=206", { portal: { 206: new Refused(500) } }), S("category=20&movieId=206&seasonId=1", { portal: { 206: new Refused(404) } }), M("category=10&movieId=106", { portal: { 106: { js: { total_items: 1, data: [file(5061, "Back Again")] } } } })] },
  { name: "a stale category", steps: [
    M("category=11&movieId=101", { portal: { 101: only("*", FILES[101]) }, sql: progress(1, "movie_101", "movie_101") }), M("category=11&movieId=101"), S("category=21&movieId=201", { portal: { 201: only("*", SEASONS[201]) } }),
    M("category=11&movieId=103", { portal: { 103: only("none", [], new Refused(500)) } }), M("category=11&movieId=103", { portal: { 103: only("none", [], { js: false }) } }), M("category=*&movieId=103", { portal: { 103: only("*", FILES[103]) } }), S("category=21&movieId=201&seasonId=5601", { portal: { 201: only("*", EPISODES["201|5601"]) } }),
  ] },
  { name: "another profile's ids", steps: [M(`category=*&movieId=${SPAN + 101}`, { sql: progress(2, `movie_${SPAN + 101}`, "x") }), S(`category=20&movieId=${SPAN + 201}`), S(`category=20&movieId=201&seasonId=${SPAN + 5601}`), M(`category=*&movieId=201&seasonId=5601&episodeId=${SPAN + 7001}`), S(`category=*&movieId=302&seasonId=m:7:${SPAN + 302}.7070~301.1`), M("category=10&movieId=101")] },
  { name: "season 0 kept before as the season list", steps: [
    S("category=20&movieId=201", { sql: keptRow("series-detail-v2:201:0:1", { origin: HOME, response: answerOf([{ ...episode(7021, 1), is_episode: 1 }]) }) }), S("category=20&movieId=201"), S("category=20&movieId=201&seasonId=0"),
    S("category=20&movieId=202", { sql: keptRow("series-detail-v2:202:0:1", { origin: HOME, response: answerOf(SEASONS[202]) }) }), S("category=20&movieId=152", { sql: keptRow("series-detail-v2:152:0:1", { origin: HOME, whole: true, response: answerOf([{ ...episode(7031, 1), is_episode: 1 }]) }) }),
  ] },
  // Odd answers: none of these says that the title is gone.
  { name: "answers without a list", steps: [{ js: null }, {}, { js: false }, { js: "" }, { js: [] }, { js: { total_items: "3" } }, { js: { data: null, total_items: null } }].flatMap((o, i) => [M(`category=10&movieId=${130 + i}`, { portal: { [130 + i]: o } }), S(`category=20&movieId=${130 + i}`, { portal: { [130 + i]: o } })]) },
  { name: "totals", steps: [14, "14", "", null, true, 2.5, " 7 "].flatMap((total, i) => [M(`category=10&movieId=${140 + i}`, { portal: { [140 + i]: { js: { total_items: total, data: [file(5400 + i, "Counted")] } } } }), S(`category=20&movieId=${140 + i}`, { portal: { [140 + i]: { js: { total_items: total, data: [season(`${5700 + i}`, 1)] } } } })]) },
  { name: "a show", steps: [...wholeShow(201, 5601, 7001), S("category=*&movieId=201&seasonId=5602&page=1"), S("category=*&movieId=201&seasonId=5602&page=1", away), S("category=*&movieId=201&seasonId=5600"), S("category=*&movieId=201&seasonId=5600&seasonNumber=1"), S("category=*&movieId=201&seasonId=5601", { sql: runOut, restart: true })] },
  { name: "season id 0", steps: [S("category=20&movieId=201&seasonId=0"), S("category=20&movieId=201"), S("category=20&movieId=205"), S("category=20&movieId=205&seasonId=0", away), S("category=20&movieId=205&seasonId=&episodeId=0")] },
  { name: "a version's TMDB, and an id twice", steps: [...wholeShow(202, 5611, 7101), S("category=20&movieId=202&seasonId=5612")] },
  { name: "many pages", steps: [S("category=*&movieId=203"), ...range(4).map((p) => S(`category=*&movieId=203&seasonId=5621&page=${p}&pageAtaTime=1`)), ...range(3).map((p) => S(`category=20&movieId=203&seasonId=5621&page=${p}`, away))] },
  { name: "no match", steps: wholeShow(205, 5641, 7401) },
  { name: "links", steps: [S("category=20&movieId=201"), ...[7002, 7003, 7004, 7005, 7999].flatMap((e) => [M(`category=*&movieId=201&seasonId=5601&episodeId=${e}`), S(`category=20&movieId=201&seasonId=5601&episodeId=${e}`)])] },
  { name: "an episodes list on the movies route", steps: [M("category=*&movieId=201&seasonId=5601"), M("category=*&movieId=201&seasonId=5601", away), M("category=*&movieId=201"), M("category=20&movieId=302&seasonId=m:7:302.7070~301.1")] },
  {
    name: "a show in parts",
    steps: [
      S("category=*&movieId=302", { sql: "INSERT INTO content_overrides (item_key, item_type, hidden, createdAt, updatedAt) VALUES ('series_305', 'series', 1, '2026', '2026');" }), S("category=*&movieId=302", away), S("category=20&movieId=301"), S("category=*&movieId=303&seasonId=0"), S("category=*&movieId=304"),
      ...range(3).map((p) => S(`category=*&movieId=302&seasonId=m:7:302.7070~301.1&page=${p}&pageAtaTime=1`)), S("category=*&movieId=302&seasonId=m%3A7%3A302.7070%7E301.1", away), S("category=*&movieId=301&seasonId=m:7:302.7070+301.1"),
      S("category=*&movieId=302&seasonId=m:6:303.6060"), S("category=*&movieId=302&seasonId=m:5:303.6050&page=1", away), S("category=21&movieId=304&seasonId=m:5:304.5050"),
      M("category=*&movieId=302&seasonId=m:7:302.7070~301.1&episodeId=8001"), S("category=*&movieId=302&seasonId=m:7:302.7070~301.1&episodeId=8001", forget), M("category=*&movieId=302&seasonId=m:7:302.7070~301.1&episodeId=8103"), M("category=*&movieId=302&seasonId=m:6:303.6060&episodeId=8301", away), M("category=*&movieId=302&seasonId=m:7:302.7070~301.1&episodeId=8999"),
    ],
  },
  { name: "a part shown again", steps: [S("category=20&movieId=305"), S("category=20&movieId=305&seasonId=m:4:305.4040"), S("category=20&movieId=305&seasonId=m:4:305.4040", away), S("category=20&movieId=305&seasonId=4040"), S("category=20&movieId=305&seasonId=m:0:305.4040")] },
  { name: "one part alone", steps: [S("category=*&movieId=311"), S("category=*&movieId=311&seasonId=m:3:311.3131"), S("category=*&movieId=311&seasonId=m:3:311.3131&page=2"), S("category=*&movieId=311", { ...away, ...forget }), S("category=*&movieId=311&page=2")] },
  { name: "TMDB's count decides", steps: [S("category=20&movieId=321", { counts: 8321 }), S("category=20&movieId=321", { ...away, ...forget, counts: 8321 }), S("category=20&movieId=321&seasonId=m:4:321.3214"), S("category=20&movieId=331"), S("category=20&movieId=332"), S("category=20&movieId=331&seasonId=m:4:331.3311"), S("category=20&movieId=332&seasonId=m:1:332.3321")] },
  { name: "parts that are gone", steps: [S("category=20&movieId=341")] },
  { name: "a part that fails", steps: [S("category=20&movieId=352", { portal: { 351: new Refused(500) } }), S("category=20&movieId=352&seasonId=m:2:351.9~352.3521", { portal: { 351: new Refused(500) } }), S("category=20&movieId=352&seasonId=m:2:351.9", { portal: { 351: new Refused(500) } })] },
  {
    name: "answers kept before", steps: [
      M("movieId=150", { sql: keptRow("movie-detail-v2:150:0:1", { origin: "http://old.example.invalid", response: answerOf([{ id: "1", name: "Kept", cmd: "/media/1.mpg", screenshot_uri: "http://old.example.invalid/api/images/tmdb/w500/keptx.jpg" }]) }) }),
      M("movieId=150", away), S("movieId=151&seasonId=88", { sql: keptRow("series-detail-v2:151:88:1", { origin: HOME, response: answerOf([episode(8801, 1), episode(8802, 2)]) }) }),
      S("movieId=151&seasonId=88", { sql: keptRow("series-detail-v2:151:0:1", { origin: AWAY, response: answerOf([season("88", 3)]) }, "2020-01-01 00:00:00.000 +00:00"), restart: true }),
      M("movieId=101", { sql: keptRow("movie-detail-v2:101:0:1", { origin: HOME, response: answerOf([]) }, LATER, 2) }),
      S("movieId=151&seasonId=89", { sql: keptRow("series-detail-v2:151:89:1", { origin: HOME, response: answerOf([], { total_items: "0" }) }) }),
    ],
  },
  { name: "left to Node", steps: [M("movieId=101&search=copper", { node: "shape" }), M("category=10&movieId=120", { node: "title_item" }), M("category=10&movieId=120", away), S("movieId=0201", { node: "shape" }), S("movieId=201&seasonId=m:7:oops", { node: "shape" }), M("category=10&movieId=160", { node: "odd_answer", portal: { 160: { js: { data: false } } } }), S("movieId=201&token=x", { node: "shape" })] },
  { name: "the portal's own shows", native: true, steps: [S("category=20&movieId=201&pageAtaTime=1&v=abc.1"), S("category=*&movieId=201&seasonId=5601&pageAtaTime=1"), S("category=vcat_3&movieId=205&seasonId=5641"), S("category=*&movieId=201&seasonId=5601&episodeId=7001&pageAtaTime=1"), S("category=*&movieId=201&seasonId=5601&episodeId=7004"), M("category=*&movieId=201&seasonId=5601&episodeId=7003"), S("category=20&movieId=302&seasonId=m:7:302.7070~301.1&page=2"), S("category=20&movieId=201", { sql: runOut })] },
  {
    name: "a second profile", profile: 2, steps: [
      M(`category=*&movieId=${SPAN + 101}`), M(`category=*&movieId=${SPAN + 101}`, away), M(`category=${SPAN + 10}&movieId=${SPAN + 103}`), ...wholeShow(SPAN + 201, SPAN + 5601, SPAN + 7001), S(`category=*&movieId=${SPAN + 201}&seasonId=${SPAN + 5602}`), M(`category=*&movieId=${SPAN + 104}`),
      M("category=10&movieId=101", { sql: progress(1, "movie_101", "movie_101") }), S("category=*&movieId=302"), S(`category=*&movieId=${SPAN + 201}&seasonId=5601`),
    ],
  },
];

// ---- Xtream ----------------------------------------------------------------------------------
const VOD: Record<string, unknown> = {
  101: { info: { name: "Copper Orchard", cover_big: "http://portal.invalid/v/101.jpg", rating: 7.5, duration_secs: 6000, plot: " A plot ", cast: "Ada Invented", releasedate: "2019-05-01", genre: "Drama" }, movie_data: { stream_id: 101, container_extension: "mkv" } },
  102: { info: { name: "Paper Comet", movie_image: `${TMDB}/w500/fromportal.jpg`, duration: "01:30:00", added: "1700000000", category_id: "10" }, movie_data: {} },
  103: { info: { description: "", country: "Nowhere" }, movie_data: { name: "Unmatched Reel" } },
};
const xe = (id: number, n: number, title = `Glass Meridian - S01E0${n}`, more: Row = {}) => ({ id: String(id), episode_num: n, title, container_extension: "mkv", info: { duration_secs: 1800 + n, movie_image: "http://portal.invalid/e.jpg", ...more } });
const INFO: Record<string, unknown> = {
  201: { info: { cover: "http://portal.invalid/c201.jpg", plot: "Plot", cast: "", genre: "Drama", rating: "8", releaseDate: "2018-01-01", category_id: "20" }, episodes: { "1": [xe(7001, 1, "The First Door"), xe(7002, 2, ""), xe(7003, 3, "Episode 3", { plot: "Told by the portal" }), xe(7004, 4)], "2": [xe(7011, 1), xe(7012, 2)], "0": [xe(7021, 1, "Making Of")] } },
  203: { info: {}, episodes: { "1": range(17).map((n) => xe(7200 + n, n, `${n}. Part ${n}`)) } },
  205: { info: { cover: "" }, episodes: { "1": [xe(7401, 1, "Season 1", { duration_secs: undefined, duration: "00:42:10" })] } },
  301: { info: {}, episodes: { "7": [xe(8001, 27, "And the Winner"), xe(8003, 3, "A Real Title")] } }, 302: { info: {}, episodes: { "7": range(16).map((n) => xe(8100 + n, n, `Episode ${n}`)) } }, 303: { info: {}, episodes: { "6": [xe(8301, 1)] } },
};
const xtream = (over: Row) => (q: Row): unknown => {
  const id = q.vod_id ?? q.series_id;
  if (id !== undefined && String(id) in over) { const o = over[String(id)]; if (o instanceof Refused) throw o; return o; }
  if (q.action === "get_vod_info") return VOD[q.vod_id] ?? { info: [], movie_data: [] };
  if (q.action === "get_series_info") return INFO[q.series_id] ?? { seasons: [], info: {}, episodes: [] };
  return [];
};
const XTREAM: Scenario[] = [
  { name: "movies", native: true, steps: [M("category=10&movieId=101"), M("category=*&movieId=101&pageAtaTime=1", away), M("category=*&movieId=102"), M("category=*&movieId=103"), M("movieId=103&seasonId=0&episodeId=0", away), M("category=*&movieId=102", { sql: runOut })] },
  { name: "gone", native: true, steps: [M("category=10&movieId=104", { sql: progress(1, "104", "movie_104") + progress(2, "104", "movie_104") }), S("category=*&movieId=204", { portal: { 204: { info: {}, episodes: [] } } }), M("category=10&movieId=999"), M("category=*&movieId=105", { portal: { 105: [] }, sql: progress(1, "movie_105", "movie_105") + progress(2, "movie_105", "movie_105") })] },
  { name: "a portal that fails", native: true, steps: [S("category=20&movieId=206", { portal: { 206: new Refused(500) } }), S("category=20&movieId=206&seasonId=1", { portal: { 206: new Refused(null) } }), S("category=20&movieId=206", { portal: { 206: INFO[205] } }),
    M("category=10&movieId=104", { portal: { 104: new Refused(500) }, sql: progress(1, "movie_104", "movie_104") }), M("category=10&movieId=104", { portal: { 104: new Refused(429) } }), M("category=10&movieId=104", { portal: { 104: { user_info: { auth: 0 } } } }), M("category=10&movieId=104", { portal: { 104: "<html>" } }),
    S("category=20&movieId=204", { portal: { 204: { user_info: { auth: 0 } } } }), S("category=20&movieId=204&seasonId=1", { portal: { 204: "" } }), M("category=*&movieId=204&seasonId=1&episodeId=7", { portal: { 204: { user_info: { auth: 0 } } } }), S("category=20&movieId=204", { portal: { 204: INFO[205] } })] },
  { name: "specials", native: true, steps: [S("category=20&movieId=201&seasonId=0"), S("category=20&movieId=201"), S("category=20&movieId=201&seasonId=0", away), S("category=20&movieId=201", away)] },
  { name: "a show", native: true, steps: [...wholeShow(201, 1, 7001), S("category=20&movieId=201&seasonId=2"), S("category=20&movieId=201&seasonId=2", away), S("category=20&movieId=201&seasonId=0"), S("category=20&movieId=201&seasonId=9"), M("category=*&movieId=201&seasonId=1&episodeId=7004"), M("category=*&movieId=201&seasonId=1&episodeId=1")] },
  { name: "pages, and no match", native: true, steps: [S("category=20&movieId=203"), ...range(3).map((p) => S(`category=20&movieId=203&seasonId=1&page=${p}`)), S("category=20&movieId=205"), S("category=20&movieId=205&seasonId=1")] },
  { name: "a show in parts", native: true, steps: [S("category=*&movieId=302"), S("category=*&movieId=302&seasonId=m:7:302.7~301.7"), S("category=*&movieId=302&seasonId=m:7:302.7~301.7&page=2", away), S("category=*&movieId=302&seasonId=m:6:303.6"), M("category=*&movieId=302&seasonId=m:7:302.7~301.7&episodeId=8001"), M("category=*&movieId=302&seasonId=m:7:302.7~301.7&episodeId=8001", forget)] },
];

// ---- a playlist ------------------------------------------------------------------------------
const entry = (name: string, url: string, group: string, more = "") => `#EXTINF:-1 group-title="${group}"${more},${name}\n${url}`;
const PLAYLIST = ["#EXTM3U", entry("Copper Orchard (2019)", "http://cdn.invalid/m/1.mkv", "Films", ' tvg-logo="http://cdn.invalid/l/1.png"'), entry("Paper Comet", "http://cdn.invalid/m/2.mp4", "Films"),
  ...range(16).map((n) => entry(`Glass Meridian S01E${String(n).padStart(2, "0")}`, `http://cdn.invalid/s/1x${n}.mkv`, "Shows", ' tvg-logo="http://cdn.invalid/l/g.png"')), entry("Glass Meridian S02E01 The Door", "http://cdn.invalid/s/2x1.mkv", "Shows")].join("\n");
const playlistScenarios = async (provider: any): Promise<Scenario[]> => {
  const all = async (list: Promise<any>) => (await list).js.data as Row[];
  const movies = await all(provider.getMovies({ category: "*", page: 1 }));
  const [show] = await all(provider.getSeries({ category: "*", page: 1 }));
  const [one, two] = movies.map((m) => m.id);
  const first = (await all(provider.getSeries({ category: "*", page: 1, movieId: show.id, seasonId: 1 })))[0].id;
  return [
    { name: "movies", native: true, steps: [M(`category=*&movieId=${one}`), M(`category=*&movieId=${one}`, away), M(`category=10&movieId=${two}&pageAtaTime=1`), M(`movieId=${two}`, { sql: runOut }), M(`movieId=${two}&seasonId=0&episodeId=0`, away)] },
    { name: "gone", native: true, steps: [M("category=10&movieId=104"), S("category=20&movieId=204"), S("category=20&movieId=204&seasonId=1")] },
    { name: "a show", native: true, steps: [...wholeShow(show.id, 1, first), S(`category=20&movieId=${show.id}&seasonId=2`), S(`category=20&movieId=${show.id}&seasonId=2`, away), S(`category=20&movieId=${show.id}&seasonId=3`)] },
  ];
};

// ---- recording -------------------------------------------------------------------------------
async function main() {
  // The waits before a retry, cut to nothing.
  const later = globalThis.setTimeout;
  (globalThis as any).setTimeout = (fn: any, ms?: number, ...args: any[]) => later(fn, ms && ms >= 1000 && ms < 60_000 && /httpClient\.ts/.test(new Error().stack ?? "") ? 0 : ms, ...args);

  // seasonMerge.ts remembers a show's parts for a minute: each scenario starts later than that, or one
  // would be answered with the parts (and the hidden ones) of the scenario before it.
  const clock = Date.now;
  let ahead = 0;
  Date.now = () => clock() + ahead;

  const { initDB, sequelize } = await import("../../../src/db");
  await initDB();
  const { loadSettings, saveSetting } = await import("../../../src/config/settings");
  await loadSettings();
  await saveSetting("catalogSnapshot", true);
  await saveSetting("catalogHold", "onDemand"); // a title's category is looked up in the database first
  await saveSetting("imageCacheGb", 200);
  const run = (sql: string, replacements: unknown[] = []) => sequelize.query(sql, { replacements });
  const rows = async (sql: string) => (await sequelize.query(sql))[0] as Row[];
  const { ConfigProfile } = await import("../../../src/models/ConfigProfile");
  const { ContentOverride } = await import("../../../src/models/ContentOverride");
  const { xtreamCache, invalidateSeriesSourceCache } = await import("../../../src/services/xtreamCache");
  const { initialConfig } = await import("../../../src/config/server");
  const { setActiveSlot } = await import("../../../src/config/profileSlots");
  const { serverManager } = await import("../../../src/serverManager");
  const { isProviderDown } = await import("../../../src/streaming/providerDown");
  const { decryptSecret } = await import("../../../src/auth/crypto");
  const { stalkerV2 } = await import("../../../src/routes/stalkerV2");
  const { startCatalogSnapshot, setHoldAllowedForTest } = await import("../../../src/content/catalog/store");
  setHoldAllowedForTest(true);
  const Hapi = await import("@hapi/hapi");
  const server = Hapi.server();
  for (const r of stalkerV2) if (r.method === "GET" && (r.path === "/api/v2/movies" || r.path === "/api/v2/series")) server.route(r);

  const insert = (table: string, row: Row) => {
    const full = Object.entries(row).filter(([, v]) => v !== undefined);
    return run(`INSERT INTO \`${table}\` (${full.map(([k]) => `\`${k}\``).join(", ")}) VALUES (${full.map(() => "?").join(", ")})`, full.map(([, v]) => (v !== null && typeof v === "object" ? JSON.stringify(v) : v)));
  };
  /** Seals opened, signatures blanked. */
  const plain = (text: string) => text.replace(/sealed:([A-Za-z0-9+/=]+)/g, (_, sealed) => `SEALED ${decryptSecret(sealed)}`).replace(/&s=[A-Za-z0-9_-]{22}/g, "&s=SIGNED");
  const md5 = (text: string) => crypto.createHash("md5").update(text).digest("hex");
  const TABLES = ["genres", "genre_overrides", "content_meta", "media_info", "system_config", "xtream_cache"];
  const dump = async (tables: string[]) => {
    const out: Row = {};
    for (const t of tables) out[t] = await Promise.all((await rows(`SELECT * FROM \`${t}\` ORDER BY rowid`)).map(async (r) => {
      const row: Row = Object.fromEntries(Object.entries(r).filter(([, v]) => v !== null));
      if (t !== "xtream_cache") return row;
      return { name: r.key, value: JSON.stringify(await xtreamCache.get(r.key)), expiresAt: r.expiresAt };
    }));
    return out;
  };

  const base = async () => {
    for (const t of ["content_cache", "content_overrides", "user_progress", "config_profiles", ...TABLES]) if (t !== "xtream_cache") await run(`DELETE FROM \`${t}\``);
    for (const r of await rows("SELECT key FROM xtream_cache")) await xtreamCache.delete(r.key);
    for (const [id, title, type, profileId] of GENRES) await insert("genres", { id, title, number: 1, alias: title, censored: 0, type, profileId, createdAt: AT, updatedAt: AT });
    await insert("genre_overrides", { genre_key: "movie_12", hidden: 1, createdAt: AT, updatedAt: AT });
    await insert("genre_overrides", { genre_key: "movie_11", hidden: 1, createdAt: AT, updatedAt: AT });
    await insert("genre_overrides", { genre_key: "p1:movie_11", hidden: 0, createdAt: AT, updatedAt: AT });
    for (const m of METAS) await insert("content_meta", m);
    for (const [profileId, itemType, itemId, width, height] of MEDIA) await insert("media_info", { profileId, itemType, itemId, width, height, fps: 23.976, codec: "hevc", createdAt: AT, updatedAt: AT });
    await insert("system_config", { key: "profile_id_slots", value: { 1: 0, 2: 1 }, createdAt: AT, updatedAt: AT });
    for (const [key, value] of Object.entries({ ...LISTS, ...stored })) await xtreamCache.set(key, value);
    await run("UPDATE xtream_cache SET expiresAt = ?", [LATER]);
    // Written past the models: their memories are dropped.
    await ContentOverride.update({ display_name: "touch" }, { where: { item_key: "none" } });
    const { Genre } = await import("../../../src/models/Genre");
    await Genre.update({ title: "touch" }, { where: { id: "none" } });
  };

  // The lists never change between scenarios, so one snapshot does.
  await base();
  await startCatalogSnapshot();

  let asked: [string, Row, unknown][] = [];
  const record = async (kind: string, config: Row, scenarios: Scenario[] | ((provider: any) => Promise<Scenario[]>), portalOf: (over: Row) => (q: Row) => unknown) => {
    Object.assign(initialConfig, { hostname: "portal.invalid", port: 80, https: false, contextPath: "stalker_portal", m3uUrl: "", xmltvUrl: "", username: "u", password: "p", mac: "00:1A:79:00:00:01", ...config });
    await base();
    const tables = await dump(TABLES);
    const out: Row[] = [];
    portal = portalOf({});
    setActiveSlot(0);
    serverManager.initProvider();
    const list = typeof scenarios === "function" ? await scenarios(serverManager.getProvider()) : scenarios;
    for (const scenario of list) {
      ahead += 61_000;
      await base();
      const profile = scenario.profile ?? 1;
      for (const id of [1, 2]) await insert("config_profiles", { id, name: `P${id}`, isActive: id === profile ? 1 : 0, config: {}, createdAt: AT, updatedAt: AT });
      await ConfigProfile.update({ name: "touch" }, { where: { id: 99 } });
      const source = profile === 1 ? "portal_series_source" : "portal_series_source@1";
      if (scenario.native) await xtreamCache.set(source, "native");
      invalidateSeriesSourceCache();
      const own: Row = await dump(["config_profiles"]);
      if (scenario.native) own.xtream_cache = [{ name: source, value: "\"native\"", expiresAt: LATER }];
      setActiveSlot(profile - 1);
      serverManager.initProvider();
      const provider = serverManager.getProvider() as any;
      const watch = (op: string, method: string) => async (args: Row) => {
        const entry: [string, Row, unknown] = [op, JSON.parse(JSON.stringify(args)), null];
        asked.push(entry);
        try {
          const answer = await provider[method](args);
          entry[2] = { ok: JSON.stringify(answer ?? null) };
          return answer;
        } catch (e: any) {
          entry[2] = isProviderDown(e) ? "down" : { failed: e?.response?.status ?? null };
          throw e;
        }
      };
      const watched: Row = { getMovies: watch("movies", "getMovies"), getSeries: watch("series", "getSeries"), getMovieLink: watch("movie_link", "getMovieLink"), getSeriesLink: watch("series_link", "getSeriesLink") };
      (serverManager as any).provider = new Proxy(provider, { get: (t, p) => watched[p as string] ?? (typeof t[p] === "function" ? t[p].bind(t) : t[p]) });

      const steps: Row[] = [];
      let removed = "";
      for (const step of scenario.steps) {
        asked = []; seasonsAsked.length = 0;
        portal = portalOf(step.portal ?? {});
        for (const sql of (step.sql ?? "").split(/;(?=\s*(?:INSERT|UPDATE|DELETE|$))/).filter((s) => s.trim())) await run(sql);
        if (step.sql) await ContentOverride.update({ display_name: "touch" }, { where: { item_key: "none" } });
        const sql = removed + (step.sql ?? "");
        removed = "";
        const before = (await rows("SELECT id FROM content_meta")).map((r) => r.id as string);
        const lists = Object.fromEntries(await Promise.all(Object.keys(LISTS).map(async (key) => [key, JSON.stringify(await xtreamCache.get(key))])));
        const hadProgress = Number((await rows("SELECT COUNT(*) AS n FROM user_progress"))[0].n);
        const detail = async () => (await rows("SELECT cacheKey, profileId, response, expiresAt FROM content_cache WHERE cacheKey LIKE '%-detail-v2:%' ORDER BY cacheKey")).filter((r) => new Date(r.expiresAt) > new Date());
        const had = new Set((await detail()).map((r) => r.cacheKey));
        const origin = step.origin ?? HOME;
        const o = new URL(origin);
        const res = await server.inject({ method: "GET", url: step.url, headers: { host: o.host, "x-forwarded-proto": o.protocol.slice(0, -1), "x-viewer": String(step.user ?? 1) } });
        // A removal runs beside the answer.
        const ids = () => rows("SELECT id FROM content_meta").then((l) => new Set(l.map((r) => r.id as string)));
        let after = await ids();
        for (let i = 0, same = 0; i < 40 && same < 3; i++) { await new Promise((r) => later(r, 15)); const now = await ids(); same = now.size === after.size ? same + 1 : 0; after = now; }
        const isPortal = initialConfig.providerType === "stalker";
        const isMovie = step.url.startsWith("/api/v2/movies");
        const byTitle = new Map<string, [Row, any][]>();
        for (const [op, args, answer] of asked) {
          const whole = isMovie ? !args.seasonId && !args.episodeId : !args.seasonId;
          if ((op !== "movies" && op !== "series") || !whole || args.page !== 1) continue;
          const list = byTitle.get(String(args.movieId)) ?? byTitle.set(String(args.movieId), []).get(String(args.movieId))!;
          list.push([args, JSON.parse((answer as any)?.ok ?? "null")?.js?.data]);
        }
        const url = new URL(step.url, HOME).searchParams.get("category") ?? "0";
        const empty = new Map<string, string>();
        for (const [id, list] of byTitle) {
          if (!list.every(([, data]) => Array.isArray(data) && data.length === 0)) continue;
          if (isPortal && !list.some(([args]) => args.category === "*")) continue;
          empty.set(`${isMovie ? "movie" : "series"}_${id}`, !isPortal || url.startsWith("vcat_") ? url : String(list[0][0].category));
        }
        for (const id of before) if (!after.has(id)) {
          if (!empty.has(id)) throw new Error(`${scenario.name} ${step.url}: ${id} went without an empty list`);
          removed += `DELETE FROM content_meta WHERE id = '${id}';`;
        }
        for (const id of empty.keys()) if (after.has(id)) throw new Error(`${scenario.name} ${step.url}: ${id} is still there`);
        for (const key of Object.keys(LISTS)) {
          const now = JSON.stringify(await xtreamCache.get(key));
          if (now !== lists[key]) removed += `UPDATE xtream_cache SET value = '${now.replace(/'/g, "''")}' WHERE key = '${key}';`;
        }
        const viewers = Number((await rows("SELECT COUNT(*) AS n FROM user_progress"))[0].n);
        if (viewers !== hadProgress) throw new Error(`${scenario.name} ${step.url}: progress went`);
        for (const [tmdbId, season] of seasonsAsked) {
          const kept = await xtreamCache.get<any>(`tmdb_tv_season_${tmdbId}_${season}`);
          asked.push(["tmdb_season", { tmdbId, season }, { ok: JSON.stringify(Array.isArray(kept) ? kept : null) }]);
        }
        // Node asks for every show in parts, Rust where the count could change the numbers.
        if (step.counts) asked.push(["tmdb_season_count", { tmdbId: step.counts }, { ok: String(TMDB_COUNTS[step.counts]) }]);
        const common = { url: step.url, origin, ...(sql ? { sql } : {}), ...(step.restart ? { restart: true } : {}), asked: asked.filter((a, i) => asked.findIndex((b) => JSON.stringify(b) === JSON.stringify(a)) === i), count: asked.length };
        const keptRows = await detail();
        if (step.node) {
          steps.push({ ...common, node: step.node });
          for (const r of keptRows) if (!had.has(r.cacheKey)) removed += keptRow(r.cacheKey, JSON.parse(plain(r.response)), LATER, r.profileId);
          continue;
        }
        steps.push({ ...common, status: res.statusCode, body: plain(res.payload), gone: [...empty].map(([id, category]) => ({ id, category, slot: profile - 1, titles: 0 })).sort((a, b) => (a.id < b.id ? -1 : 1)), kept: Object.fromEntries(keptRows.map((r) => [r.cacheKey, md5(plain(r.response))])) });
      }
      out.push({ name: scenario.name, slot: profile - 1, tables: own, steps });
    }
    const target = path.join(here, `title-open-${kind}.json`);
    fs.writeFileSync(target, JSON.stringify({ isPortal: initialConfig.providerType === "stalker", tables, scenarios: out }) + "\n");
    const all = out.flatMap((s) => s.steps as Row[]);
    const answers = all.filter((s) => s.body);
    console.log(`${kind}: ${answers.length} answers (${answers.filter((s) => s.status !== 200).length} errors), ${all.length - answers.length} left to Node, ${all.reduce((n, s) => n + s.count, 0)} questions; ${fs.statSync(target).size} bytes`);
    if (process.argv.includes("--show")) for (const s of all) console.log(s.url, s.origin === HOME ? "" : "(away)", s.asked.map((a: any) => a[0]).join(","), s.gone?.length ? `GONE ${JSON.stringify(s.gone)}` : "", "\n  ", String(s.body ?? s.node).slice(0, 900), "\n");
  };

  await record("stalker", { providerType: "stalker" }, STALKER, stalker);
  await record("xtream", { providerType: "xtream", contextPath: "" }, XTREAM, xtream);
  await record("m3u", { providerType: "m3u", m3uUrl: `data:audio/x-mpegurl;base64,${Buffer.from(PLAYLIST).toString("base64")}` }, playlistScenarios, () => () => []);
}

main().then(() => process.exit(0), (e) => { console.error(e); process.exit(1); });
