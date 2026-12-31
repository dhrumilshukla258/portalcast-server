// Writes rust/tests/cases/catalog-page.json: what Node does to each item of an "All Movies" /
// "All Series" page before it goes out (src/routes/stalkerV2/movies.ts and series.ts, the
// category "*" branch): the route's own changes (id, poster fallback; for a series the series
// flag and text fallbacks), then routes/stalkerV2/shared.ts enrichArtworkFromTmdb (stored
// details and signed image addresses, the title group's rating and details, upstream fields
// dropped, title_key / clean_name) and, for movies, content/mediaInfo.ts withVideoInfo.
// Each case: the items as the catalog list holds them, the settings and address used, and the
// page's data as sent. rust/crates/catalog/src/catalog_page.rs must give the same.
// Run: node scripts/in-temp.mjs rust/tests/cases/gen-catalog-page.ts
import fs from "fs";
import os from "os";
import path from "path";

const SECRET = "test-secret-for-the-page-parity-cases-only-9876543210";
process.env.JWT_SECRET = SECRET;
process.env.SQLITE_DB_PATH = fs.mkdtempSync(path.join(os.tmpdir(), "pc-gen-catalog-page-"));
const here = path.dirname(new URL(import.meta.url).pathname.replace(/^\/([A-Za-z]:)/, "$1"));

const AT = "2026-12-16 10:00:00.000 +00:00";
const TMDB = "https://image.tmdb.org/t/p";
const ORIGIN = "https://stream.example.invalid";

type Meta = Record<string, string | number | null>;
const META: Meta[] = [
  { id: "movie_1", type: "movie", tmdbId: 100, poster: `${TMDB}/w500/abcd1234.jpg`, backdrop: `${TMDB}/original/back5678.jpg`, backdropHd: `${TMDB}/w1280/hd999999.jpg`, overview: "Overview one", cast: "A, B", director: "D1", trailerKey: "tr1", groupKey: "movie:g1", isRepresentative: 1, imdbId: "tt001", imdbRating: 7.25, imdbVotes: 150, rating: 6.75, ratingCount: 40, rtRating: "91%", metascore: 70 },
  { id: "movie_2", type: "movie", tmdbId: 100, poster: null, groupKey: "movie:g1", isRepresentative: 0, rating: 8.05, ratingCount: 2, overview: "Overview two", cast: "", director: "D2" },
  { id: "movie_3", type: "movie", tmdbId: null, poster: "http://portal.invalid/p3.jpg", groupKey: "movie:g3", isRepresentative: 1, rating: 6.4, imdbRating: 9.1, imdbVotes: 5, overview: "Three" },
  { id: "movie_4", type: "movie", tmdbId: 0, poster: `${TMDB}/w500/four4444.jpg`, groupKey: "movie:g4", isRepresentative: null, rating: 0.25 },
  { id: "movie_5", type: "movie", tmdbId: 55, poster: "", backdrop: null, backdropHd: "", overview: "", cast: null, trailerKey: "", groupKey: null },
  { id: "movie_6", type: "movie", tmdbId: 66, poster: `${TMDB}/w342/six66666.png`, groupKey: "movie:g6", isRepresentative: 0, imdbRating: 3.5, imdbVotes: 19, metascore: 0 },
  { id: "movie_7", type: "movie", tmdbId: 67, poster: `${TMDB}/w342/seven777.webp`, groupKey: "movie:g6", isRepresentative: 1, imdbId: "tt007", imdbRating: 5.55, imdbVotes: 20, rtRating: "", cast: "Seven cast", director: "Seven dir", overview: "Seven overview" },
  { id: "movie_8", type: "movie", tmdbId: 88, poster: `${TMDB}/W500/abcd1234.jpg`, backdrop: `${TMDB}/w500/ab.jpg`, backdropHd: "http://portal.invalid/hd8.jpg", groupKey: "movie:g8", isRepresentative: 1, rating: 9.95, ratingCount: 5 },
  { id: "movie_11", type: "movie", tmdbId: 111, poster: `${TMDB}/w185/eleven11.jpg`, groupKey: "movie:g11", isRepresentative: 1, imdbRating: 0, rating: 7, ratingCount: 1000 },
  { id: "movie_null", type: "movie", tmdbId: 5, poster: "http://portal.invalid/null.jpg", groupKey: "movie:gnull", rating: 1.05, ratingCount: 9 },
  { id: "series_101", type: "series", tmdbId: 300, poster: `${TMDB}/w500/series01.jpg`, backdrop: `${TMDB}/w780/sback001.jpg`, overview: "Series overview", cast: "S cast", groupKey: "series:s1", isRepresentative: 1, rating: 7, ratingCount: 3, imdbId: "tt101" },
  { id: "series_103", type: "series", tmdbId: null, poster: null, groupKey: "series:s3", isRepresentative: 1, rating: 8.15 },
];
const MEDIA: [number, string, string, number, number, number | null, string | null][] = [
  [1, "movie", "1", 1920, 1080, 23.976, "h264"],
  [1, "movie", "3", 3840, 1600, null, null],
  [0, "movie", "2", 1280, 720, 25, "hevc"],
  [1, "episode", "4", 640, 480, 29.97, "mpeg2"],
  [1, "movie", "11", 720, 576, 50, "h264"],
  [2, "movie", "1", 1920, 800, 24, "av1"],
  [1, "movie", "2533274790395911", 1920, 1080, 24, "h264"],
];

const movie = (id: number | null, name: string | undefined, extra: Record<string, unknown> = {}) => ({
  num: id, ...(name === undefined ? {} : { name }), stream_type: "movie", stream_id: id, stream_icon: `http://portal.invalid/icon${id}.jpg`, rating: "7.1",
  year: "", added: "1700000000", category_id: "10", container_extension: "m3u8", custom_sid: "", direct_source: "",
  screenshot_uri: `http://portal.invalid/${id}.jpg`, description: "", actors: "", director: "", genres_str: "Drama", rating_imdb: "7.1",
  rating_mpaa: "", age: "", country: "", duration: "120", ...extra,
});
const MOVIES = [
  movie(1, "Alpha HD", { year: "2016" }),
  movie(2, "Star Wars : Beta - Hindi", { screenshot_uri: "", year: "2001", description: "-" }),
  movie(3, "Gamma (2019)", { year: "2019", description: "Portal text", actors: "Portal actors" }),
  movie(4, "Delta", { screenshot_uri: "/stalker_portal/misc/logos/4.png" }),
  movie(5, "Zee5 : Epsilon", { screenshot_uri: "https://elsewhere.invalid/api/images/proxy?u=abc&s=xyz" }),
  movie(6, "Zeta 4K", { screenshot_uri: "http://other.invalid/api/images/tmdb/w500/abcd1234.jpg", description: "No description available" }),
  movie(7, "Ben 10: Alien Force", { description: undefined }),
  movie(8, "Eta", { backdrop_path: "http://portal.invalid/b8.jpg", director: "Portal dir" }),
  movie(10, "Iota - Tam", { stream_icon: "", screenshot_uri: "" }),
  movie(11, "Kappa", { cmd: "/media/11.mpg", year: 2011 }),
  movie(null, "Lambda"),
  movie(13, undefined, { title: "Titled Mu (2020)", year: "2020-01-01" }),
  movie(14, "Nu", { screenshot_uri: "http://portal.invalid/a b.jpg" }),
].map((m) => JSON.parse(JSON.stringify(m)));

const series = (id: number, name: string, extra: Record<string, unknown> = {}) => ({
  num: id, name, series_id: id, cover: `http://portal.invalid/cover${id}.jpg`, plot: "", cast: "", director: "", genre: "", releaseDate: "",
  last_modified: "", rating: 0, category_id: "20", youtube_trailer: "", episode_run_time: "", backdrop_path: [],
  screenshot_uri: "", description: "", actors: "", genres_str: "", rating_imdb: "0", rating_mpaa: "", age: "", country: "", ...extra,
});
const SERIES = [
  series(101, "Show One [Hindi]", { plot: "Plot one", cast: "Cast one", genre: "Drama", releaseDate: "2018" }),
  series(102, "Show Two", { screenshot_uri: "http://portal.invalid/s2.jpg", description: "Own text", cover: "" }),
  series(103, "Colors Marathi Show Three", { backdrop_path: ["http://portal.invalid/b.jpg"], is_series: 0 }),
];

type Scenario = { name: string; kind: "movie" | "series"; items: any[]; imageCacheGb?: number; profileId?: number; origin?: string; seriesFlag?: string; owner?: string | null };
const scenarios: Scenario[] = [
  { name: "movies", kind: "movie", items: MOVIES },
  { name: "movies, image cache off", kind: "movie", items: MOVIES, imageCacheGb: 0 },
  { name: "movies, no active profile", kind: "movie", items: MOVIES.slice(0, 4), profileId: 0 },
  { name: "movies, another address", kind: "movie", items: MOVIES.slice(0, 7), origin: "http://192.168.1.5:3000", profileId: 2 },
  { name: "series", kind: "series", items: SERIES },
  { name: "series, own flag", kind: "series", items: SERIES, seriesFlag: "kind_series" },
  { name: "empty page", kind: "movie", items: [] },
  // Sealed links are recorded opened, after "SEALED ": every seal is different.
  { name: "upstream stream link", kind: "movie", items: [movie(1, "A"), movie(20, "B", { cmd: "http://portal.invalid/play/20.ts" }), movie(22, "C", { cmd: "ffmpeg http://portal.invalid/play/22.ts" }), movie(23, "D", { cmd: `${ORIGIN}/api/proxy?t=23` }), movie(24, "E", { cmd: null })] },
  { name: "long ids and other letters in addresses", kind: "movie", items: [movie(2533274790395911, "Long"), movie(25, "\u00c9t\u00e9", { screenshot_uri: "http://portal.invalid/\u00e9t\u00e9/\u{1f3ac}.jpg" }), movie(26, "Tab", { screenshot_uri: "http://portal.invalid/a\tb.jpg" }), movie(27, "Scheme", { screenshot_uri: "httpx://portal.invalid/a.jpg" }), movie(28, "No picture", { screenshot_uri: [] })] },
  { name: "local title", kind: "movie", items: [movie(1, "A"), { ...movie(21, "Local"), is_local: 1 }] },
  // Whose details the items get (enrichArtworkFromTmdb ownerId): not a page, no route changes.
  { name: "a title's files", kind: "movie", items: MOVIES, owner: "1" },
  { name: "a title's files, a title without details", kind: "movie", items: MOVIES.slice(0, 4), owner: "987654" },
  { name: "an episode's files", kind: "movie", items: MOVIES, owner: null },
  { name: "owner 0 is each item's own", kind: "movie", items: MOVIES, owner: "0" },
  { name: "a series' items by one title", kind: "series", items: SERIES, owner: "102" },
];

async function main() {
  const { initDB, sequelize } = await import("../../../src/db");
  await initDB();
  const { loadSettings, saveSetting } = await import("../../../src/config/settings");
  await loadSettings();
  const run = (sql: string, replacements: unknown[] = []) => sequelize.query(sql, { replacements });
  const rows = async (sql: string) => (await sequelize.query(sql))[0] as Record<string, unknown>[];
  for (const m of META) {
    const cols = Object.keys(m);
    await run(`INSERT INTO content_meta (${cols.map((c) => `\`${c}\``).join(", ")}, createdAt, updatedAt) VALUES (${cols.map(() => "?").join(", ")}, ?, ?)`, [...Object.values(m), AT, AT]);
  }
  for (const r of MEDIA) await run("INSERT INTO media_info (profileId, itemType, itemId, width, height, fps, codec, createdAt, updatedAt) VALUES (?, ?, ?, ?, ?, ?, ?, ?, ?)", [...r, AT, AT]);

  const { enrichArtworkFromTmdb } = await import("../../../src/routes/stalkerV2/shared");
  const { withVideoInfo } = await import("../../../src/content/mediaInfo");
  const { seriesFlag } = await import("../../../src/config/server");
  const { isSealed, unsealCmd } = await import("../../../src/infra/sealedCmd");
  const cases = [];
  for (const s of scenarios) {
    await saveSetting("imageCacheGb", s.imageCacheGb ?? 200);
    await saveSetting("seriesFlag", s.seriesFlag ?? "is_series");
    const origin = s.origin ?? ORIGIN;
    const profileId = s.profileId ?? 1;
    let data: any[];
    if (s.owner !== undefined) {
      data = await enrichArtworkFromTmdb(s.items, s.kind, origin, s.owner);
    } else if (s.kind === "movie") {
      // movies.ts, category "*": the route's own changes, then the page's.
      const pageData = s.items.map((m: any) => ({ ...m, id: String(m.stream_id), screenshot_uri: m.screenshot_uri || m.stream_icon || "" }));
      data = await withVideoInfo(await enrichArtworkFromTmdb(pageData, "movie", origin), profileId, "movie", (m: any) => m.stream_id ?? m.id);
    } else {
      // series.ts, category "*".
      const pageData = s.items.map((x: any) => ({
        ...x,
        id: String(x.series_id),
        [seriesFlag()]: 1,
        screenshot_uri: x.screenshot_uri || x.cover || "",
        description: x.description || x.plot || "",
        actors: x.actors || x.cast || "",
        genres_str: x.genres_str || x.genre || "",
      }));
      data = await enrichArtworkFromTmdb(pageData, "series", origin);
    }
    cases.push({
      name: s.name, kind: s.kind, origin, profileId, imageCacheGb: s.imageCacheGb ?? 200, seriesFlag: s.seriesFlag ?? "is_series",
      ...(s.owner !== undefined ? { owner: s.owner ?? false } : {}),
      items: s.items.map((i) => JSON.stringify(i)),
      data: data.map((i) => JSON.stringify(isSealed(i.cmd) ? { ...i, cmd: `SEALED ${unsealCmd(i.cmd)}` } : i)),
    });
  }
  const tables = {
    content_meta: await rows(`SELECT ${[...new Set(META.flatMap((m) => Object.keys(m)))].map((c) => `\`${c}\``).join(", ")} FROM content_meta ORDER BY rowid`),
    media_info: await rows("SELECT profileId, itemType, itemId, width, height, fps, codec FROM media_info ORDER BY rowid"),
  };
  fs.writeFileSync(path.join(here, "catalog-page.json"), JSON.stringify({ secret: SECRET, tables, cases }, null, 1) + "\n");
  console.log(`catalog-page.json: ${cases.length} cases`);
  await sequelize.close();
}

main().then(() => process.exit(0), (e) => { console.error(e); process.exit(1); });
