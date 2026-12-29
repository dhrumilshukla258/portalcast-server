// Writes rust/tests/cases/local-titles.json, the snapshot it reads
// (rust/tests/cases/local-titles/snapshot-<version>.bin) and rust/crates/base/src/language_names.in: whole
// answers from Node's own routes over a library of invented titles. Movies and series (My
// Library's lists, searches with and without the provider's titles, files, seasons, episodes),
// and the routes that show local pictures and labels: versions, details, browse, rows, similar,
// My List, Watched and watch progress. The first state holds every table Rust reads, a later one only those that
// changed. xtream_cache's `key` is written as `name` (the secrets scan takes a "key" for one).
// `node: true` marks what Rust leaves to Node.
// Run: node scripts/in-temp.mjs rust/tests/cases/gen-local-titles.ts
import fs from "fs";
import os from "os";
import path from "path";

const SECRET = "test-secret-for-the-route-parity-cases-only-9876543210";
process.env.JWT_SECRET = SECRET;
process.env.SQLITE_DB_PATH = fs.mkdtempSync(path.join(os.tmpdir(), "pc-gen-local-titles-"));
const here = path.dirname(new URL(import.meta.url).pathname.replace(/^\/([A-Za-z]:)/, "$1"));

const HOST = { host: "tv.example.invalid:3000" };
const OTHER = { ...HOST, "x-forwarded-proto": "https", "x-forwarded-host": "play.example.invalid" };
const TMDB = "https://image.tmdb.org/t/p";
/** Sequelize's date text, `day` days into 2026. */
const at = (day: number, ms = 0) => new Date(Date.UTC(2026, 0, 1 + day, 10, 0, 0, ms)).toISOString().replace("T", " ").replace("Z", " +00:00");
const AT = at(0);
type Row = Record<string, unknown>;

const TABLES = ["config_profiles", "genres", "genre_overrides", "content_overrides", "content_cache", "catalog_changes", "xtream_cache", "content_meta", "content_genres", "content_countries", "content_themes",
  "media_info", "local_items", "media_files", "people", "title_people", "user_list", "user_progress"];

// ---- the provider's lists --------------------------------------------------------------------
const movie = (id: number, name: string, extra: Row = {}) => ({ num: id, name, stream_type: "movie", stream_id: id, stream_icon: `http://portal.invalid/${id}.jpg`, year: "", added: "1700000000", category_id: "10", ...extra });
const show = (id: number, name: string) => ({ num: id, name, series_id: id, cover: `http://portal.invalid/c${id}.jpg`, plot: `Plot ${id}`, cast: "", genre: "Drama", category_id: "20" });
const LISTS: Record<string, unknown[]> = {
  vod_streams_10: [movie(1, "Copper Lantern - Hindi"), movie(2, "Lantern Hill (2019) 4K"), movie(3, "Quiet Orchard"), ...Array.from({ length: 13 }, (_, i) => movie(i + 11, `Harbour Tale ${i + 11}`))],
  series_list_20: [show(101, "Glass Meridian : Season 1"), show(102, "Lantern Street"), show(103, "Tin Parade")],
};

// ---- the library -----------------------------------------------------------------------------
const track = (language: string | null | undefined, more: Row = {}) => ({ index: 1, codec: "aac", language, channels: 6, title: null, ...more });
const file = (id: number, itemId: number, more: Row = {}): Row => ({ id, itemId, libraryId: 1, root: "/library", relPath: `${itemId}/${id}.mkv`, size: 1000 + id, mtimeMs: 1767261600000 + id * 1000.5, container: "mkv", duration: 5400 + id, height: 1080, ...more });
const item = (id: number, name: string, more: Row = {}): Row => ({ id, libraryId: 1, kind: "movie", root: "/library", relPath: String(id), name, year: null, createdAt: at(id), ...more });

const ITEMS: Row[] = [
  item(1, "Copper Lantern", { year: "2015" }),
  item(2, "Lantern Unmatched", { year: "2011" }),
  item(3, "Paper Comet (folder name)"),
  item(4, "Lantern Missing", { missingSince: AT }),
  item(5, "Lantern Without Files"),
  item(6, "Zero Minutes", { createdAt: at(7) }),
  item(7, "Café Lumineux", { year: "2020", createdAt: at(7) }),
  item(8, "Straße nach Süden", { createdAt: at(7) }),
  item(9, "Regional Tongue"),
  item(10, "Moon Base Nine", { year: "2009" }),
  item(11, "Moonbase", { year: "2010" }),
  item(12, "The And Of", { year: "19x9" }),
  item(13, "2012", { year: "2009" }),
  item(14, "Harbour Tale 14"),
  item(15, "Harbor's & Tale"),
  item(16, "Big Reel"), item(17, "Small Reel"), item(18, "Odd Reel"), item(19, "Last Reel"),
  item(31, "Glass Meridian", { kind: "series", year: "2018" }),
  item(32, "Lantern Row", { kind: "series" }),
  item(33, "Tin Parade", { kind: "series" }),
  item(34, "Unstored Season", { kind: "series" }),
  item(35, "Stamped Show", { kind: "series" }),
  item(36, "Long Runner", { kind: "series" }),
  item(37, "Gone Show", { kind: "series", missingSince: AT }),
  item(38, "Empty Show", { kind: "series" }),
];

const SUBS = [{ index: 3, codec: "subrip", language: "eng", forced: true }, { index: 4, codec: "ass", language: null }, { index: 5, codec: "mov_text", forced: 0 }];
const SIDECARS = [{ relPath: "1/a.en.srt", language: "en", forced: false, format: "srt" }, { relPath: "1/a.vtt", language: null, forced: true, format: "vtt" }];
const FILES: Row[] = [
  file(1, 1, { height: 800, versionLabel: "1080p", audioTracks: [track("mal", { default: true }), track("eng", { title: "Commentary \"one\"" }), track("mal")] }),
  file(2, 1, { height: 2160, hdr: "HDR10", versionLabel: "2160p", audioTracks: [track("mal"), track("und")], subtitleTracks: SUBS, sidecars: SIDECARS }),
  file(3, 1, { height: 2160, versionLabel: "Director's Cut", hdr: "Dolby Vision", audioTracks: [track("eng"), track("hin"), track("tam")] }),
  file(4, 1, { height: null, versionLabel: "SD", missingSince: AT, audioTracks: [track("fra")] }),
  file(5, 2, { height: null, versionLabel: "4K", duration: null, container: null, audioTracks: [track(" ENG "), track("english"), track("en_us"), track(undefined)] }),
  file(6, 3, { height: 720, audioTracks: [] }),
  file(7, 3, { height: 720, versionLabel: "720p", duration: 5429.999 }),
  file(8, 3, { height: 0, versionLabel: "1080p", duration: 5430 }),
  file(9, 4), file(10, 5, { missingSince: AT }),
  file(11, 6, { height: null, duration: 20, versionLabel: "" }),
  file(12, 7, { height: 1799, audioTracks: [track("ger"), track("fre"), track("sr")] }),
  file(13, 8, { height: 699.5, versionLabel: "uhd" }), file(14, 9, { audioTracks: [track("pt-BR"), track("eng")] }),
  file(15, 10, { height: 576, versionLabel: "Extended · Cut" }), file(16, 11, { height: null, versionLabel: "Uhd" }), file(17, 12), file(18, 13), file(19, 14), file(20, 15),
  file(21, 16, { height: 2160 }), file(22, 17, { height: 480 }), file(23, 18, { height: 1000, hdr: "HLG" }), file(24, 19),
];
const ep = (id: number, itemId: number, season: number | null, episode: number | null, more: Row = {}) => file(id, itemId, { season, episode, ...more });
const NFO = { title: "Nfo", plot: "A plot with \"quotes\"", rating: 7.35, premiered: "2018-02-03", runtime: 40, directors: ["Ada Invented", "Bo Madeup"] };
FILES.push(
  ep(101, 31, 1, 1, { height: 720, episodeTitle: "The Small Copy", audioTracks: [track("eng")] }),
  ep(102, 31, 1, 1, { height: 1080, episodeTitle: "The First Door", nfo: NFO, thumb: "31/a.jpg", audioTracks: [track("eng")], subtitleTracks: SUBS, sidecars: SIDECARS }),
  ep(103, 31, 1, 1, { height: 1080, episodeTitle: "Same Height Later" }),
  ep(104, 31, 1, 3, { episodeEnd: 4, episodeTitle: "Two at Once", mtimeMs: null, thumb: "31/b.jpg" }),
  ep(105, 31, 1, 2, { duration: null, nfo: { plot: "", rating: 0, premiered: null, directors: [] } }),
  ep(106, 31, null, 5, { nfo: { rating: "8", directors: [null, "Cy Notreal"] } }),
  ep(107, 31, 0, 2, { episodeTitle: "Making Of" }), ep(108, 31, 0, 1), ep(109, 31, 2, 1, { episodeEnd: 1 }), ep(110, 31, 2, 9, { missingSince: AT }), ep(111, 31, 1, null),
  ep(112, 31, 10, 1), ep(113, 31, 1, 0, { episodeTitle: "Prologue" }),
  ep(121, 32, 1, 1, { episodeTitle: "S01E07 renamed", thumb: "" }), ep(122, 32, 1, 2, { episodeTitle: "12 - 07 - 2020" }),
  ep(131, 33, 1, 1), ep(132, 33, 1, 2, { episodeTitle: "Ep. 2", duration: 0 }), ep(133, 33, 1, 3, { episodeTitle: "Kept Name", duration: 10 }), ep(134, 33, 2, 1),
  ep(141, 34, 1, 1), ep(142, 34, 2, 1), ep(143, 34, 3, 1),
  ...[1, 2, 3].map((n) => ep(150 + n, 35, 1, n, { episodeTitle: "Stamped Show" })), ep(154, 35, 1, 4, { episodeTitle: "Stamped Show: Season 1" }), ep(155, 35, 1, 5, { episodeTitle: "Season 1" }), ep(156, 35, 1, 6, { episodeTitle: "A Real Name" }),
  ...Array.from({ length: 17 }, (_, i) => ep(200 + i, 36, 1, i + 1)),
  ep(230, 37, 1, 1), ep(231, 38, 1, 1, { missingSince: AT }),
);

const meta = (id: string, more: Row): Row => ({ id, type: id.startsWith("series") ? "series" : "movie", isRepresentative: 1, enrichedAt: AT, ...more });
const local = (id: string, more: Row): Row => meta(id, { portalCategoryId: "local", ...more });
const METAS: Row[] = [
  local("movie_L1", { name: "Copper Lantern (2015)", trimmedName: "Copper Lantern", year: "2015", tmdbId: 1001, groupKey: "movie:tmdb:1001", poster: "local-art:1:poster:1767000000", backdrop: `${TMDB}/w1280/copperback1.jpg`, backdropHd: "local-art:cmovie_L1:backdrop:1767000001",
    logo: "local-art:1:logo:", overview: "A lantern is found.", cast: "Ada Invented, Bo Madeup", director: "Cy Notreal", tagline: "Light \"it\"", ageRating: "PG", runtime: 118, studios: "Madeup Films", collection: "Lanterns", writers: "Di Fictive", premiered: "2015-03-04", imdbId: "tt9000001", imdbRating: 7.25, imdbVotes: 400, rating: 6.9, ratingCount: 90, rtRating: "91%", metascore: 77 }),
  local("movie_L3", { name: "Paper Comet", trimmedName: "", year: "", poster: `${TMDB}/w500/papercomet.jpg`, backdrop: "http://art.example.invalid/raw.jpg", overview: "", tmdbId: 1003, groupKey: "movie:tmdb:1003", rating: 5.5, ratingCount: 9 }),
  local("movie_L7", { name: "", poster: "local-art:7:poster", isRepresentative: 0 }),
  local("movie_L10", { name: "Moon Base Nine", year: "2009", poster: "local-art:10:poster:5:extra", groupKey: "movie:moon" }),
  local("movie_L14", { name: "Harbour Tale 14", groupKey: "movie:h14", poster: "local-art:14", isRepresentative: 0 }),
  local("series_L31", { name: "Glass Meridian", trimmedName: "Glass Meridian", year: "2018", tmdbId: 2001, groupKey: "series:tmdb:2001", poster: "local-art:31:poster:9", overview: "Glass and time.", tagline: "Tick", ageRating: "TV-14", runtime: 45, studios: "Glassworks", collection: "Not shown", premiered: "2018-01-01", logo: `${TMDB}/w500/glasslogo.png`, rating: 8.05, ratingCount: 40 }),
  local("series_L33", { name: "Tin Parade", groupKey: "series:tin", isRepresentative: 0 }),
  local("series_L34", { name: "Unstored Season", tmdbId: 2004 }),
  local("series_L35", { name: "Stamped Show", tmdbId: 2005 }),
  local("series_L36", { name: "Long Runner", groupKey: "series:alone" }),
  meta("movie_1", { name: "Copper Lantern - Hindi", trimmedName: "Copper Lantern", year: "2015", tmdbId: 1001, groupKey: "movie:tmdb:1001", portalCategoryId: "10", poster: `${TMDB}/w500/copperposter.jpg`, isRepresentative: 0 }),
  meta("movie_2", { name: "Lantern Hill (2019) 4K", trimmedName: "Lantern Hill", year: "2019", tmdbId: 1010, groupKey: "movie:tmdb:1010", portalCategoryId: "10", poster: "local-art:cmovie_2:poster:1767000009", backdrop: "local-art:cmovie_2:backdrop:3", logo: "local-art:cmovie_2:logo:4", rating: 7, ratingCount: 60 }),
  meta("movie_14", { name: "Harbour Tale 14", groupKey: "movie:h14", portalCategoryId: "10" }),
  meta("series_101", { name: "Glass Meridian : Season 1", trimmedName: "Glass Meridian", year: "2018", groupKey: "series:tmdb:2001", portalCategoryId: "20", isRepresentative: 0 }),
  meta("series_103", { name: "Tin Parade", tmdbId: 2003, groupKey: "series:tin", portalCategoryId: "20" }),
];
const GENRES: [string, string][] = [["movie_L1", "Drama"], ["movie_L1", "Adventure"], ["movie_L3", "Comedy"], ["movie_2", "Drama"], ["movie_1", "Drama"], ["series_L31", "Mystery"], ["series_L31", "Drama"], ["series_103", "Drama"], ["movie_L10", "Sci-Fi"]];
const tmdbEpisode = (number: number, more: Row = {}) => ({ number, name: `Told ${number}`, overview: `Overview ${number}`, still: `${TMDB}/w400/still${number}x.jpg`, runtime: 40 + number, airDate: `2018-01-0${number}`, ...more });
const SEASONS: Record<string, unknown> = {
  tmdb_tv_season_2001_1: [tmdbEpisode(1), tmdbEpisode(2, { overview: null }), tmdbEpisode(3, { still: null }), tmdbEpisode(5, { overview: "Long ".repeat(500) }), tmdbEpisode(5, { name: "  Episode 5 ", overview: "The later one counts" })],
  tmdb_tv_season_2001_2: { _none: true },
  tmdb_tv_season_2001_10: [],
  tmdb_tv_season_2003_1: [tmdbEpisode(1, { name: null }), tmdbEpisode(2, { runtime: null }), tmdbEpisode(3)],
  tmdb_tv_season_2005_1: Array.from({ length: 6 }, (_, i) => tmdbEpisode(i + 1)),
};

// ---- requests --------------------------------------------------------------------------------
interface Ask { url: string; headers?: Record<string, string>; publicBaseUrl?: string; imageCacheGb?: number; user?: number; node?: boolean }
const M = (q: string, more: Partial<Ask> = {}): Ask => ({ url: `/api/v2/movies?${q}`, ...more });
const S = (q: string, more: Partial<Ask> = {}): Ask => ({ url: `/api/v2/series?${q}`, ...more });
const U = (url: string, more: Partial<Ask> = {}): Ask => ({ url, ...more });
const other = { headers: OTHER };
const LIBRARY: Ask[] = [
  M("category=local"), M("category=local&page=2&pageAtaTime=1"), M("category=local&page=3"), M("category=local&page=2", other), M("category=local&page=2", { imageCacheGb: 0 }), M("category=local&page=2", { publicBaseUrl: "https://set.example.invalid/base" }),
  M("category=local&page=2&v=VERSION&movieId=0"), M("category=local&page=3&v=VERSION&movieId="), M("category=local&page=3&v=old.1&sort=added"),
  ...["lantern", "copper+lantern", "lantren", "lantern+2015", "2015", "moonbase", "moon+base", "moonbase+2009", "mon", "the", "the+and+of", "of+the+lantern", "2012", "2009+2012", "caf%C3%A9", "cafe+lumin", "strasse", "stra%C3%9Fe", "harbors+and+tale", "harbour's%20tale", "harbor%26tale", "comet+folder", "missing", "without+files", "zzzz", "reel+small"].map((q) => M(`category=local&search=${q}`)),
  M("category=local&search=+"), M("category=local&search=%21%21&page=2"), M("category=local&search=&page=3"),
  S("category=local"), S("category=local", other), S("category=local&v=VERSION"), S("category=local&page=2"), S("category=local&search=lantern"), S("category=local&search=glas+meridain"), S("category=local&search=glass+2018"),
  // Among the provider's titles, the library's first.
  ...["lantern", "copper", "harbour", "lantern+2019", "tale+14", "cafe", "orchard", "nothinglikeit", "moonbase", "comet", "harbor"].map((q) => M(`category=*&search=${q}`)),
  M("category=*&search=harbour&page=2"), M("category=*&search=harbour&page=3"), M("category=*&search=lantern&v=VERSION"), M("category=*&search=lantern", other), M("category=*&search=lantern", { imageCacheGb: 0 }),
  M("category=*&search=reel"), M("category=*&search=regional", { node: true }), M("category=*&search=%21", { node: true }),
  ...["glass", "lantern", "parade", "tin+parad", "runner", "meridian+2018"].map((q) => S(`category=*&search=${q}`)), S("category=*&search=glass", other),
  M("category=10"), M("category=10&page=2"), S("category=20"), M("category=*&page=2"),
  // A title's files.
  M("movieId=L1"), M("movieId=L1&category=*", other), M("movieId=L1&category=local&v=VERSION", { imageCacheGb: 0 }), M("movieId=L2&category=*"), M("movieId=L3&seasonId=0&episodeId=0"), M("movieId=L4"), M("movieId=L5"), M("movieId=L6"), M("movieId=L999"), M("movieId=L7&episodeId="), M("movieId=L33&category=*"),
  M("movieId=LF2&category=*"), M("movieId=LF2", other), M("movieId=LF4"), M("movieId=LF9"), M("movieId=LF999"), M("movieId=LF104"),
  M("movieId=L31&seasonId=L31S1&episodeId=LF102&category=*"), M("movieId=L31&episodeId=LF104", other), M("movieId=L31&episodeId=LF107"), M("movieId=L32&episodeId=LF102"), M("movieId=L31&episodeId=LF110"), M("movieId=L31&episodeId=LF999"), M("movieId=L37&episodeId=LF230"),
  M("movieId=L31&episodeId=LF111", { node: true }), M("movieId=L01", { node: true }),
  // Seasons and episodes.
  S("movieId=L31"), S("movieId=L31&category=*&seasonId=0", other), S("movieId=L31&seasonId="), S("movieId=L1"), S("movieId=L999"), S("movieId=L38"), S("movieId=L37"), S("movieId=L32&category=local"),
  S("movieId=L31&seasonId=L31S1&category=*&page=1&pageAtaTime=1"), S("movieId=L31&seasonId=L31S1", other), S("movieId=L31&seasonId=L31S1", { imageCacheGb: 0 }), S("movieId=L31&seasonId=L31S1&page=2"), S("movieId=L31&seasonId=L31S2&seasonNumber=7"), S("movieId=L31&seasonId=L31S0&seasonNumber=1"), S("movieId=L31&seasonId=L31S10"), S("movieId=L31&seasonId=L31S4"), S("movieId=L31&seasonId=77&page=3"), S("movieId=L999&seasonId=L999S1&page=2"),
  S("movieId=L32&seasonId=L32S1"), S("movieId=L33&seasonId=L33S1"), S("movieId=L35&seasonId=L35S1"), S("movieId=L36&seasonId=L36S1&page=2"), S("movieId=L36&seasonId=L99S1&page=9"),
  S("movieId=L34&seasonId=L34S1", { node: true }), S("movieId=L33&seasonId=L33S2", { node: true }), S("movieId=LF1", { node: true }),
  // Where a local title's picture or label shows.
  U("/api/v2/discover/variants?id=movie_1"), U("/api/v2/discover/variants?id=movie_L1", other), U("/api/v2/discover/variants?id=movie_14"), U("/api/v2/discover/variants?id=series_101"), U("/api/v2/discover/variants?id=series_103"), U("/api/v2/discover/variants?id=movie_L10", { imageCacheGb: 0 }),
  U("/api/v2/discover/details?id=movie_L1"), U("/api/v2/discover/details?id=movie_1", other), U("/api/v2/discover/details?id=movie_2"), U("/api/v2/discover/details?type=series&raw=L31"),
  U("/api/v2/discover/browse?type=movie"), U("/api/v2/discover/browse?type=series", other), U("/api/v2/discover/browse?type=movie&genre=Drama"), U("/api/v2/discover/rows?type=movie&genres=Drama,Comedy"), U("/api/v2/discover/similar?id=movie_2"),
  U("/api/user/list"), U("/api/user/list", other), U("/api/user/list", { user: 2 }), U("/api/user/watched"), U("/api/user/progress"), U("/api/user/progress", other), U("/api/user/progress", { user: 2 }),
];

function writeLanguageNames(): number {
  const names = new Intl.DisplayNames(["en"], { type: "language" });
  const letters = "abcdefghijklmnopqrstuvwxyz";
  const lines: string[] = [];
  for (const a of letters) for (const b of letters) for (const c of letters) {
    const code = a + b + c;
    const name = names.of(code);
    if (name && name.toLowerCase() !== code) lines.push(`    (${JSON.stringify(code)}, ${JSON.stringify(name)}),`);
  }
  fs.writeFileSync(path.join(here, "..", "..", "crates", "base", "src", "language_names.in"), `&[\n${lines.join("\n")}\n]\n`);
  return lines.length;
}

async function main() {
  const { initDB, sequelize } = await import("../../../src/db");
  await initDB();
  const { loadSettings, saveSetting } = await import("../../../src/config/settings");
  await loadSettings();
  await saveSetting("catalogSnapshot", true);
  const run = (sql: string, replacements: unknown[] = []) => sequelize.query(sql, { replacements });
  const rows = async (sql: string) => (await sequelize.query(sql))[0] as Row[];
  const { ConfigProfile } = await import("../../../src/models/ConfigProfile");
  const { Genre } = await import("../../../src/models/Genre");
  const { xtreamCache } = await import("../../../src/services/xtreamCache");
  const { clearDiscoverCache } = await import("../../../src/services/discoverCache");
  const insert = (table: string, row: Row) => {
    const full: Row = { ...row };
    if (["local_items", "media_files", "content_meta"].includes(table)) { full.createdAt ??= AT; full.updatedAt ??= AT; }
    const cols = Object.keys(full);
    const value = (v: unknown) => (v !== null && typeof v === "object" ? JSON.stringify(v) : v);
    return run(`INSERT INTO \`${table}\` (${cols.map((c) => `\`${c}\``).join(", ")}) VALUES (${cols.map(() => "?").join(", ")})`, Object.values(full).map(value));
  };
  await run("INSERT INTO config_profiles (id, name, isActive, config, createdAt, updatedAt) VALUES (1, 'P1', 1, '{}', ?, ?)", [AT, AT]);
  await ConfigProfile.update({ name: "touch" }, { where: { id: 99 } }); // clears the active-profile memo
  for (const [id, title, type] of [["1_movie_10", "Hindi | Dubbed", "movie"], ["1_series_20", "Tamil", "series"]]) await run("INSERT INTO genres (id, title, number, alias, censored, type, profileId, createdAt, updatedAt) VALUES (?, ?, 1, ?, 0, ?, 1, ?, ?)", [id, title, id, type, AT, AT]);
  await Genre.update({ title: "touch" }, { where: { id: "none" } }); // clears the genres memo
  const { setChangeCapture } = await import("../../../src/content/catalog/changes");
  await setChangeCapture(sequelize, true);
  for (const r of ITEMS) await insert("local_items", r);
  for (const r of FILES) await insert("media_files", r);
  for (const r of METAS) await insert("content_meta", r);
  for (const [id, value] of GENRES) await run("INSERT INTO content_genres (contentId, value, isRepresentative) VALUES (?, ?, 1)", [id, value]);
  await run("INSERT INTO content_countries (contentId, value, isRepresentative) VALUES ('movie_L1', 'India', 1)");
  for (const [type, id] of [["movie", "L1"], ["movie", "2"], ["movie", "L16"]]) await run("INSERT INTO media_info (profileId, itemType, itemId, width, height, fps, codec, createdAt, updatedAt) VALUES (1, ?, ?, 1920, 800, 24, 'hevc', ?, ?)", [type, id, AT, AT]);
  await run("INSERT INTO people (id, tmdbPersonId, name, photo) VALUES (1, 11, 'Ada Invented', '/adainvented.jpg'), (2, NULL, 'Bo Madeup', 'local-art:x')");
  await run("INSERT INTO title_people (titleKey, personId, kind, role, sortOrder) VALUES ('movie_L1', 2, 'cast', 'Keeper', 0), ('movie:1001', 1, 'cast', 'Lead', 0)");
  for (const [i, id] of ["movie_L1", "series_L31", "movie_2", "movie_L3", "movie_L14", "movie_1"].entries()) await run("INSERT INTO user_list (userId, profileId, contentId, addedAt) VALUES (1, 1, ?, ?)", [id, 1_700_000_000_000 - i]);
  for (const [media, metaOf] of [["LF2", { catalogId: "movie_L1", title: "Copper Lantern", screenshot_uri: "http://old.example.invalid/api/images/local?a=1.poster.3&s=abc" }], ["LF102", { catalogId: "series_L31", screenshot_uri: "local-art:f102:still:7" }], ["2", { catalogId: "movie_2" }]] as const)
    await run("INSERT INTO user_progress (userId, profileId, mediaId, progress, completed, meta, createdAt, updatedAt) VALUES (1, 1, ?, 60, 0, ?, ?, ?)", [media, JSON.stringify(metaOf), AT, at(1, media.length)]);

  for (const [key, value] of Object.entries({ ...LISTS, ...SEASONS })) await xtreamCache.set(key, value);
  const wanted = Object.keys({ ...LISTS, ...SEASONS }).length;
  for (let i = 0; i < 200 && Number((await rows("SELECT COUNT(*) AS n FROM xtream_cache"))[0].n) < wanted; i++) await new Promise((r) => setTimeout(r, 50));
  const { startCatalogSnapshot, catalogSnapshot } = await import("../../../src/content/catalog/store");
  await startCatalogSnapshot();
  const snap = catalogSnapshot();
  if (!snap) throw new Error("no snapshot");
  const { dataDir } = await import("../../../src/infra/paths");
  const dir = path.join(here, "local-titles");
  fs.mkdirSync(dir, { recursive: true });
  for (const f of fs.readdirSync(dir)) if (/^snapshot-\d+\.bin$/.test(f)) fs.rmSync(path.join(dir, f));
  const snapshotFile = `snapshot-${snap.version}.bin`;
  fs.copyFileSync(path.join(dataDir, "catalog", snapshotFile), path.join(dir, snapshotFile));

  const Hapi = await import("@hapi/hapi");
  const { serverConfig, isPortal } = await import("../../../src/config/server");
  const { registerHttpCaching } = await import("../../../src/infra/httpCaching");
  const { catalogAnswerVersion } = await import("../../../src/infra/answerVersion");
  const { stalkerV2 } = await import("../../../src/routes/stalkerV2");
  const { discoverRoutes, discoverDetailsRoute } = await import("../../../src/routes/discover");
  const { userRoutes } = await import("../../../src/routes/account/user");
  const { createJWT } = await import("../../../src/auth/jwt");
  const { primeViewers } = (await import("../../../src/content/viewers")) as any;
  await primeViewers?.();
  const server = Hapi.server({ routes: serverConfig.routes });
  const asked = new Set(LIBRARY.map((a) => a.url.split("?")[0]));
  const taken = new Set<string>();
  for (const r of [...stalkerV2, discoverDetailsRoute, ...discoverRoutes, ...userRoutes]) {
    if (r.method !== "GET" || !asked.has(r.path) || taken.has(r.path)) continue;
    taken.add(r.path);
    server.route(r);
  }
  if (taken.size !== asked.size) throw new Error(`no route for ${[...asked].filter((p) => !taken.has(p))}`);
  registerHttpCaching(server);

  const nowMs = Date.now();
  const catalogVersion = (await catalogAnswerVersion())!;
  let known: Record<string, string> = {};
  const states: { name: string; tables: Record<string, unknown>; cases: Row[] }[] = [];
  const record = async (name: string, asks: Ask[]) => {
    const tables: Record<string, unknown> = {};
    const now: Record<string, string> = {};
    for (const t of TABLES) {
      const list = (await rows(`SELECT * FROM \`${t}\` ORDER BY rowid`)).map((r) => Object.fromEntries(Object.entries(r).filter(([, v]) => v !== null).map(([k, v]) => [t === "xtream_cache" && k === "key" ? "name" : k, v])));
      now[t] = JSON.stringify(list);
      if (now[t] !== known[t]) tables[t] = list;
    }
    known = now;
    const cases: Row[] = [];
    for (const a of asks) {
      const url = a.url.replace("VERSION", catalogVersion);
      const headers = a.headers ?? HOST;
      const imageCacheGb = a.imageCacheGb ?? 200;
      const publicBaseUrl = a.publicBaseUrl ?? "";
      const user = a.user ?? 1;
      const common = { url, ...(headers === HOST ? {} : { headers }), publicBaseUrl, imageCacheGb, user };
      if (a.node) { cases.push({ ...common, node: true }); continue; }
      await saveSetting("imageCacheGb", imageCacheGb);
      await saveSetting("publicBaseUrl", publicBaseUrl);
      const authorization = `Bearer ${createJWT({ userId: user, email: "a@example.invalid", role: "user" }, 3600)}`;
      const res = await server.inject({ method: "GET", url, headers: { ...headers, authorization } });
      if (res.statusCode !== 200) throw new Error(`${name} ${url}: ${res.statusCode} ${res.payload}`);
      cases.push({ ...common, body: res.payload, year: String(res.headers["cache-control"] ?? "").includes("immutable") });
    }
    states.push({ name, tables, cases });
  };

  await record("a library", LIBRARY);

  // A scan: one renamed, one back, one gone, one matched, a file replaced.
  await run("UPDATE local_items SET name = 'Lantern Renamed', updatedAt = ? WHERE id = 2", [at(40)]);
  await run("UPDATE local_items SET missingSince = NULL, updatedAt = ? WHERE id = 4", [at(40)]);
  await run("UPDATE local_items SET missingSince = ?, updatedAt = ? WHERE id = 1", [at(40), at(40)]);
  await run("UPDATE media_files SET missingSince = ?, updatedAt = ? WHERE id = 20", [at(40), at(40)]);
  await insert("content_meta", local("movie_L16", { name: "Lantern Reel", poster: "local-art:16:poster:2" }));
  clearDiscoverCache();
  await record("after a scan", [
    M("category=local&search=lantern"), M("category=*&search=lantern"), M("category=local&search=reel"), M("category=local&page=2"), M("category=local&search=harbor"), M("movieId=L15"), M("movieId=L1"), U("/api/v2/discover/variants?id=movie_1"), U("/api/user/progress"),
  ]);

  await run("DELETE FROM media_files");
  await run("DELETE FROM local_items");
  clearDiscoverCache();
  await record("no library", [M("category=local"), M("category=local&search=lantern&page=2"), S("category=local"), M("category=*&search=lantern"), S("category=*&search=glass"), M("movieId=L1"), S("movieId=L31"), U("/api/v2/discover/variants?id=movie_1"), U("/api/user/progress")]);

  const out = path.join(here, "local-titles.json");
  fs.writeFileSync(out, JSON.stringify({ secret: SECRET, file: snapshotFile, catalogVersion, nowMs, isPortal: isPortal(), states }) + "\n");
  const all = states.flatMap((s) => s.cases);
  console.log(`${writeLanguageNames()} language names; ${all.filter((c) => c.body).length} answers, ${all.filter((c) => c.node).length} left to Node; ${fs.statSync(out).size} bytes`);
  if (process.argv.includes("--show")) for (const c of all) console.log(c.url, String(c.body ?? "node").slice(0, 1500), "\n");
}

main().then(() => process.exit(0), (e) => { console.error(e); process.exit(1); });
