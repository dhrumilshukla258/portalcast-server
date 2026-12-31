// Writes rust/tests/cases/catalog-route.json and the snapshot file it reads
// (rust/tests/cases/catalog-route/snapshot-<version>.bin): whole answers of GET /api/v2/movies and
// /api/v2/series with category=* from Node's own routes (src/routes/stalkerV2, the season merge
// included) behind its GET caching (src/infra/httpCaching.ts). Each state: the tables Rust reads,
// then requests with their body and Cache-Control; `node: true` marks what Rust leaves to Node.
// Run: node scripts/in-temp.mjs rust/tests/cases/gen-catalog-route.ts
import fs from "fs";
import os from "os";
import path from "path";

const SECRET = "test-secret-for-the-route-parity-cases-only-9876543210";
process.env.JWT_SECRET = SECRET;
process.env.SQLITE_DB_PATH = fs.mkdtempSync(path.join(os.tmpdir(), "pc-gen-catalog-route-"));
const here = path.dirname(new URL(import.meta.url).pathname.replace(/^\/([A-Za-z]:)/, "$1"));

const AT = "2026-12-22 10:00:00.000 +00:00";
const HOST = { host: "tv.example.invalid:3000" };
const movie = (id: number, name: string, extra: Record<string, unknown> = {}) => ({ num: id, name, stream_type: "movie", stream_id: id, stream_icon: `http://portal.invalid/${id}.jpg`, rating: "7.1", year: "", added: "1700000000", category_id: "10", ...extra });
const show = (id: number, name: string) => ({ num: id, name, series_id: id, cover: `http://portal.invalid/c${id}.jpg`, plot: `Plot ${id}`, cast: "", genre: "Drama" });
const LISTS: Record<string, unknown[]> = {
  vod_streams_10: Array.from({ length: 20 }, (_, i) => movie(i + 1, `Film ${i + 1} (20${String(i).padStart(2, "0")}) - Hindi`)),
  vod_streams_11: Array.from({ length: 12 }, (_, i) => movie(i + 31, `Other ${i + 31} 4K`, { year: "2020", category_id: "11" })),
  vod_streams_12: [movie(60, "Hidden one")],
  "vod_streams_Krími & Drama": [movie(61, "First case"), movie(62, "Second case")],
  series_list_20: Array.from({ length: 16 }, (_, i) => show(i + 101, `Show ${i + 101}`)),
};
const TABLES = ["config_profiles", "genres", "genre_overrides", "content_overrides", "content_cache", "catalog_changes", "xtream_cache", "content_meta", "media_info", "local_items", "media_files"];

interface Ask { url: string; headers?: Record<string, string>; publicBaseUrl?: string; node?: boolean }
const PLAIN: Ask[] = [
  { url: "/api/v2/movies?category=*" },
  { url: "/api/v2/movies?category=*&page=2&pageAtaTime=1" },
  { url: "/api/v2/movies?category=%2A&page=3&sort=added" },
  { url: "/api/v2/movies?category=*&page=9" },
  { url: "/api/v2/movies?category=*&page=1&search=&movieId=0" },
  { url: "/api/v2/movies?category=*&page=1&v=VERSION" },
  { url: "/api/v2/movies?category=*&page=1&v=VERSION&seasonId=0" },
  { url: "/api/v2/movies?category=*&page=1&v=old.1.0.0.1" },
  { url: "/api/v2/movies?category=*", headers: { ...HOST, "x-forwarded-proto": "https", "x-forwarded-host": "play.example.invalid" } },
  { url: "/api/v2/movies?category=*", headers: { ...HOST, "x-forwarded-proto": "https, http", "x-forwarded-host": " a.example.invalid , b.example.invalid" } },
  { url: "/api/v2/movies?category=*", headers: { ...HOST, "x-forwarded-proto": "", "x-forwarded-host": "" } },
  { url: "/api/v2/movies?category=*", publicBaseUrl: "https://set.example.invalid/base" },
  { url: "/api/v2/series?category=*" },
  { url: "/api/v2/series?category=*&page=2&v=VERSION" },
  { url: "/api/v2/movies?category=*&search=film" },
  { url: "/api/v2/movies?category=*&search=film&page=2&v=VERSION" },
  { url: "/api/v2/movies?category=*&page=1&search=othr+4k" },
  { url: "/api/v2/movies?category=*&page=1&search=Film%2012%20hindi" },
  { url: "/api/v2/movies?category=*&page=1&search=hidden" },
  { url: "/api/v2/movies?category=*&page=1&search=film&page=1", node: true },
  { url: "/api/v2/series?category=*&page=1&search=show%20103" },
  { url: "/api/v2/movies?category=*&search=caf%C3%A9" },
  { url: "/api/v2/movies?category=10&page=1" },
  { url: "/api/v2/movies?category=10&page=2&v=VERSION" },
  { url: "/api/v2/movies?category=11&sort=added" },
  { url: "/api/v2/series?category=20&page=2" },
  { url: "/api/v2/movies?category=10&search=film" },
  { url: "/api/v2/movies?category=10&search=film&page=2&v=VERSION" },
  { url: "/api/v2/movies?category=10&search=flim%2012" },
  { url: "/api/v2/movies?category=11&search=film" },
  { url: "/api/v2/movies?category=11&search=othr%2020" },
  { url: "/api/v2/movies?category=10&search=%21" },
  { url: "/api/v2/movies?category=77&search=film" },
  { url: "/api/v2/series?category=20&search=show%20103" },
  { url: "/api/v2/movies?category=*&search=%E6%97%A5%E6%9C%AC" },
  // A provider may name its categories in words, and an app may send what the route does not know.
  { url: "/api/v2/movies?category=Kr%C3%ADmi%20%26%20Drama" },
  { url: "/api/v2/movies?category=Kr%C3%ADmi+%26+Drama&search=second&other=1" },
  { url: "/api/v2/movies?category=*&page=2&other=1&movieId=" },
  { url: "/api/v2/movies?category=0" },
  { url: "/api/v2/movies" },
  { url: "/api/v2/series?category=&page=1" },
  { url: "/api/v2/movies?category=vcat_1", node: true },
];

async function main() {
  const { initDB, sequelize } = await import("../../../src/db");
  await initDB();
  const { loadSettings, saveSetting } = await import("../../../src/config/settings");
  await loadSettings();
  await saveSetting("catalogSnapshot", true);
  const run = (sql: string, replacements: unknown[] = []) => sequelize.query(sql, { replacements });
  const rows = async (sql: string) => (await sequelize.query(sql))[0] as Record<string, unknown>[];
  const { ConfigProfile } = await import("../../../src/models/ConfigProfile");
  const { Genre } = await import("../../../src/models/Genre");
  const { GenreOverride } = await import("../../../src/models/GenreOverride");
  const { ContentOverride } = await import("../../../src/models/ContentOverride");
  const { ContentCache } = await import("../../../src/models/ContentCache");
  const { xtreamCache } = await import("../../../src/services/xtreamCache");
  await run("INSERT INTO config_profiles (id, name, isActive, config, createdAt, updatedAt) VALUES (1, 'P1', 1, '{}', ?, ?)", [AT, AT]);
  await ConfigProfile.update({ name: "touch" }, { where: { id: 99 } }); // clears the active-profile memo
  for (const [id, type] of [["1_movie_10", "movie"], ["1_movie_11", "movie"], ["1_movie_12", "movie"], ["1_movie_*", "movie"], ["1_series_20", "series"]]) {
    await run("INSERT INTO genres (id, title, number, alias, censored, type, profileId, createdAt, updatedAt) VALUES (?, ?, 1, ?, 0, ?, 1, ?, ?)", [id, ({ "1_movie_10": "Hindi | Dubbed", "1_series_20": "Tamil" } as Record<string, string>)[id] ?? `T ${id}`, id, type, AT, AT]);
  }
  await Genre.update({ title: "touch" }, { where: { id: "none" } }); // clears the genres memo
  await GenreOverride.create({ genre_key: "p1:movie_12", hidden: true } as any);
  const meta = (m: Record<string, unknown>) => {
    const cols = Object.keys(m);
    return run(`INSERT INTO content_meta (${cols.map((c) => `\`${c}\``).join(", ")}, createdAt, updatedAt) VALUES (${cols.map(() => "?").join(", ")}, ?, ?)`, [...Object.values(m), AT, AT]);
  };
  await meta({ id: "movie_1", type: "movie", tmdbId: 100, poster: "https://image.tmdb.org/t/p/w500/abcd1234.jpg", overview: "Overview one", groupKey: "movie:g1", isRepresentative: 1, imdbRating: 7.25, imdbVotes: 150 });
  await meta({ id: "movie_31", type: "movie", tmdbId: 131, poster: "http://portal.invalid/p31.jpg", groupKey: "movie:g31", isRepresentative: 1, originalLanguage: "en", rating: 6.5, ratingCount: 40 });
  await meta({ id: "series_101", type: "series", tmdbId: 300, poster: "https://image.tmdb.org/t/p/w500/series01.jpg", overview: "Series overview", groupKey: "series:s1", isRepresentative: 1, rating: 7, ratingCount: 30 });
  await run("INSERT INTO media_info (profileId, itemType, itemId, width, height, fps, codec, createdAt, updatedAt) VALUES (1, 'movie', '2', 1920, 1080, 25, 'h264', ?, ?)", [AT, AT]);

  const { setChangeCapture } = await import("../../../src/content/catalog/changes");
  await setChangeCapture(sequelize, true);
  for (const [key, list] of Object.entries(LISTS)) await xtreamCache.set(key, list);
  const { startCatalogSnapshot, catalogSnapshot } = await import("../../../src/content/catalog/store");
  await startCatalogSnapshot();
  const snap = catalogSnapshot();
  if (!snap) throw new Error("no snapshot");
  const { dataDir } = await import("../../../src/infra/paths");
  const dir = path.join(here, "catalog-route");
  fs.mkdirSync(dir, { recursive: true });
  for (const f of fs.readdirSync(dir)) if (/^snapshot-\d+\.bin$/.test(f)) fs.rmSync(path.join(dir, f));
  const file = `snapshot-${snap.version}.bin`;
  fs.copyFileSync(path.join(dataDir, "catalog", file), path.join(dir, file));

  const Hapi = await import("@hapi/hapi");
  const { serverConfig, isPortal } = await import("../../../src/config/server");
  const { registerHttpCaching } = await import("../../../src/infra/httpCaching");
  const { catalogAnswerVersion } = await import("../../../src/infra/answerVersion");
  const { stalkerV2 } = await import("../../../src/routes/stalkerV2");
  const { generateCacheKey } = await import("../../../src/routes/stalkerV2/shared");
  const server = Hapi.server({ routes: serverConfig.routes });
  server.route(stalkerV2.filter((r) => r.path === "/api/v2/movies" || r.path === "/api/v2/series"));
  registerHttpCaching(server);

  const nowMs = Date.now();
  // Taken once: only the first state's requests ask at it.
  const catalogVersion = (await catalogAnswerVersion())!;
  const states: unknown[] = [];
  const record = async (name: string, asks: Ask[]) => {
    const tables: Record<string, unknown> = {};
    for (const t of TABLES) tables[t] = await rows(`SELECT * FROM \`${t}\` ORDER BY rowid`);
    const cases = [];
    for (const a of asks) {
      const publicBaseUrl = a.publicBaseUrl ?? "";
      const url = () => a.url.replace("VERSION", catalogVersion);
      if (publicBaseUrl) await saveSetting("publicBaseUrl", publicBaseUrl);
      const headers = a.headers ?? HOST;
      const res = a.node ? null : await server.inject({ method: "GET", url: url(), headers });
      if (publicBaseUrl) await saveSetting("publicBaseUrl", "");
      if (res && res.statusCode !== 200 && res.statusCode !== 302) throw new Error(`${name} ${url()}: ${res.statusCode} ${res.payload}`);
      cases.push({ url: url(), headers, publicBaseUrl, isPortal: isPortal(), ...(res?.statusCode === 302 ? { location: res.headers.location } : res ? { body: res.payload, cacheControl: res.headers["cache-control"] } : { node: true }) });
    }
    states.push({ name, tables, cases });
  };

  await record("plain", PLAIN);

  await ContentOverride.create({ item_key: "movie_2", item_type: "movie", display_name: "Renamed", hidden: false } as any);
  await ContentOverride.create({ item_key: "movie_3", item_type: "movie", hidden: true } as any);
  // Moved to another category, and one put last: a search leaves the first out and keeps its own order.
  await ContentOverride.create({ item_key: "movie_4", item_type: "movie", hidden: false, original_category_id: "10", target_category_id: "88" } as any);
  await ContentOverride.create({ item_key: "movie_20", item_type: "movie", hidden: false, sort_order: 1 } as any);
  await record("overrides", [{ url: "/api/v2/movies?category=*" }, { url: "/api/v2/movies?category=*&page=2" }, { url: "/api/v2/movies?category=*&search=film" }, { url: "/api/v2/movies?category=*&search=renamed" }, { url: "/api/v2/movies?category=10&search=film" }, { url: "/api/v2/movies?category=88&search=film" }, { url: "/api/v2/movies?category=10" }]);

  // Answers Node kept for the same query: a live one is Node's, an old one is not used.
  const kept = (page: string, ms: number) => ContentCache.create({ cacheKey: generateCacheKey("movies", { page, category: "*" }), profileId: 1, response: { kept: page }, expiresAt: new Date(nowMs + ms) } as any);
  await kept("1", 3600_000);
  await kept("2", -3600_000);
  await record("kept answers", [{ url: "/api/v2/movies?category=*&page=1", node: true }, { url: "/api/v2/movies?category=*&page=2" }, { url: "/api/v2/movies?category=*" }]);
  const probe = await server.inject({ method: "GET", url: "/api/v2/movies?category=*&page=1", headers: HOST });
  if (probe.payload !== '{"kept":"1"}') throw new Error(`the kept answer was not used: ${probe.payload.slice(0, 80)}`);

  await xtreamCache.set("vod_streams_11", [movie(90, "New one")]);
  await record("list changed", [{ url: "/api/v2/movies?category=*&page=2" }, { url: "/api/v2/movies?category=11" }, { url: "/api/v2/movies?category=*&search=new" }, { url: "/api/v2/series?category=*" }]);

  // A local-library title: its matches come first in Node's searches.
  await run("INSERT INTO local_items (libraryId, kind, root, relPath, name, year, createdAt, updatedAt) VALUES (1, 'movie', '/m', 'Film.mkv', 'Film at home', '2020', ?, ?)", [AT, AT]);
  await run("INSERT INTO media_files (itemId, libraryId, height, createdAt, updatedAt) VALUES (1, 1, 1080, ?, ?)", [AT, AT]);
  const { clearDiscoverCache } = await import("../../../src/services/discoverCache");
  clearDiscoverCache(); // as every scan does: Node keeps its list of local titles until then
  await record("local titles", [{ url: "/api/v2/movies?category=*&search=film" }, { url: "/api/v2/series?category=*&search=show" }]);

  fs.writeFileSync(path.join(here, "catalog-route.json"), JSON.stringify({ secret: SECRET, file, catalogVersion, nowMs, states }) + "\n");
  console.log(`${file}: ${fs.statSync(path.join(dir, file)).size} bytes; ${states.length} states; catalog-route.json: ${fs.statSync(path.join(here, "catalog-route.json")).size} bytes`);
}

main().then(() => process.exit(0), (e) => { console.error(e); process.exit(1); });
