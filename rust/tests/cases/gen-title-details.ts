// Writes rust/tests/cases/title-details.json: whole answers of GET /api/v2/discover/details from
// Node's own route (src/routes/discover/index.ts discoverDetailsRoute) behind its GET caching
// (src/infra/httpCaching.ts), read from the database (the catalogSnapshot setting is off). The
// tables Rust reads (content_meta, people, title_people) are dumped once, then each request is
// recorded with its status, body and Cache-Control.
// Run: node scripts/in-temp.mjs rust/tests/cases/gen-title-details.ts
import fs from "fs";
import os from "os";
import path from "path";

const SECRET = "test-secret-for-the-route-parity-cases-only-9876543210";
process.env.JWT_SECRET = SECRET;
process.env.SQLITE_DB_PATH = fs.mkdtempSync(path.join(os.tmpdir(), "pc-gen-title-details-"));
const here = path.dirname(new URL(import.meta.url).pathname.replace(/^\/([A-Za-z]:)/, "$1"));

const AT = "2026-12-22 10:00:00.000 +00:00";
const HOST = { host: "tv.example.invalid:3000" };
const OTHER = { ...HOST, "x-forwarded-proto": "https", "x-forwarded-host": "play.example.invalid" };
const TABLES = ["content_meta", "people", "title_people"];

interface Ask { name: string; url: string; headers?: Record<string, string>; imageCacheGb?: number }
const ASKS: Ask[] = [
  { name: "a full title", url: "/api/v2/discover/details?id=movie_1" },
  { name: "a full title, image cache off", url: "/api/v2/discover/details?id=movie_1", imageCacheGb: 0 },
  { name: "fields from other group members", url: "/api/v2/discover/details?id=movie_2" },
  { name: "a runtime of 0 is a value", url: "/api/v2/discover/details?id=movie_3" },
  { name: "no groupKey, people by own id", url: "/api/v2/discover/details?id=movie_4" },
  { name: "empty groupKey, fields null and empty", url: "/api/v2/discover/details?id=movie_9" },
  { name: "people by another member's key", url: "/api/v2/discover/details?id=movie_6" },
  { name: "own id before the tmdb key", url: "/api/v2/discover/details?id=movie_8" },
  { name: "no people at all", url: "/api/v2/discover/details?id=movie_10" },
  { name: "a series", url: "/api/v2/discover/details?id=series_1" },
  { name: "type and raw, series", url: "/api/v2/discover/details?type=series&raw=1" },
  { name: "type and raw, movie", url: "/api/v2/discover/details?type=movie&raw=2" },
  { name: "type show is a movie", url: "/api/v2/discover/details?type=show&raw=1" },
  { name: "id wins over type and raw", url: "/api/v2/discover/details?id=movie_1&type=series&raw=1" },
  { name: "an empty id falls back to type and raw", url: "/api/v2/discover/details?id=&type=series&raw=1" },
  { name: "asked at a version", url: "/api/v2/discover/details?id=movie_4&v=old.1.0.0.1" },
  { name: "unknown movie", url: "/api/v2/discover/details?id=movie_999" },
  { name: "unknown series by type and raw", url: "/api/v2/discover/details?type=series&raw=999" },
  { name: "another origin", url: "/api/v2/discover/details?id=movie_1", headers: OTHER },
  { name: "another origin, no photos", url: "/api/v2/discover/details?id=movie_10", headers: OTHER },
];

async function main() {
  const { initDB, sequelize } = await import("../../../src/db");
  await initDB();
  const { loadSettings, saveSetting } = await import("../../../src/config/settings");
  await loadSettings();
  await saveSetting("catalogSnapshot", false);
  const run = (sql: string, replacements: unknown[] = []) => sequelize.query(sql, { replacements });
  const rows = async (sql: string) => (await sequelize.query(sql))[0] as Record<string, unknown>[];
  const meta = (m: Record<string, unknown>) => {
    const cols = Object.keys(m);
    return run(`INSERT INTO content_meta (${cols.map((c) => `\`${c}\``).join(", ")}, createdAt, updatedAt) VALUES (${cols.map(() => "?").join(", ")}, ?, ?)`, [...Object.values(m), AT, AT]);
  };
  const person = (id: number, name: string, photo: string | null, tmdb: number | null) =>
    run("INSERT INTO people (id, tmdbPersonId, name, photo) VALUES (?, ?, ?, ?)", [id, tmdb, name, photo]);
  const credit = (titleKey: string, personId: number, kind: string, role: string | null, sortOrder: number) =>
    run("INSERT INTO title_people (titleKey, personId, kind, role, sortOrder) VALUES (?, ?, ?, ?, ?)", [titleKey, personId, kind, role, sortOrder]);

  const LOGO = "https://image.tmdb.org/t/p/w500/logo1.png";
  await meta({ id: "movie_1", type: "movie", tmdbId: 100, groupKey: "movie:g1", tagline: "A \"quoted\" line\nwith café \\ and  ", ageRating: "PG-13", runtime: 120, studios: "Studio A, Studio B", collection: "Saga", originalTitle: "Original", premiered: "2020-01-02", writers: "W One, W Two", logo: LOGO });
  await meta({ id: "movie_2", type: "movie", tmdbId: 100, groupKey: "movie:g1", tagline: "", ageRating: null, runtime: null, studios: "", logo: "" });
  await meta({ id: "movie_3", type: "movie", tmdbId: 0, groupKey: "movie:g2", runtime: 0, tagline: "Zero first" });
  await meta({ id: "movie_3b", type: "movie", groupKey: "movie:g2", runtime: 90, tagline: "Other", ageRating: "R", logo: "http://portal.invalid/logo3.png" });
  await meta({ id: "movie_4", type: "movie", tagline: "Alone", runtime: 80 });
  await meta({ id: "movie_5", type: "movie", tmdbId: 500, groupKey: "movie:g3", ageRating: "TV-MA" });
  await meta({ id: "movie_6", type: "movie", groupKey: "movie:g3", tagline: "Six" });
  await meta({ id: "movie_8", type: "movie", tmdbId: 800, groupKey: "movie:g8", studios: "Eight" });
  await meta({ id: "movie_9", type: "movie", groupKey: "", tagline: "", ageRating: "", runtime: null, logo: "" });
  await meta({ id: "movie_10", type: "movie", tmdbId: 1000, groupKey: "movie:g10", tagline: "No people", logo: "/api/images/tmdb/w500/abcd.jpg" });
  await meta({ id: "series_1", type: "series", tmdbId: 300, groupKey: "series:s1", tagline: "A series", runtime: 45, originalTitle: "Serie", premiered: "2019-05-05" });

  await person(1, "Ann Actor", "/ann1234.jpg", 11);
  await person(2, "Bob Director", "https://portal.invalid/bob.png", 12);
  await person(3, "Cy Creator", null, null);
  await person(4, "Dee Writer", "", null);
  await person(5, "Eve Extra", "/eve1234.jpg", 15);
  await person(6, "Fay Famed", "http://portal.invalid/fay.jpg", null);
  // Out of billing order, with a tie in it.
  await credit("movie:100", 5, "cast", "Third", 2);
  await credit("movie:100", 1, "cast", "Lead", 0);
  await credit("movie:100", 6, "cast", null, 2);
  await credit("movie:100", 2, "director", null, 0);
  await credit("movie:100", 4, "writer", "Story", 0);
  await credit("movie:100", 3, "creator", "Show runner", 0);
  await credit("movie:100", 4, "producer", "Not shown", 1);
  await credit("movie_4", 1, "cast", "Own list", 0);
  await credit("movie:500", 2, "director", "Via a version", 0);
  await credit("movie:500", 1, "cast", null, 0);
  await credit("movie_8", 5, "cast", "Own", 0);
  await credit("movie:800", 1, "cast", "Shared", 0);
  await credit("series:300", 3, "creator", "Creator", 0);
  await credit("series:300", 1, "cast", "Star", 0);

  const Hapi = await import("@hapi/hapi");
  const { serverConfig } = await import("../../../src/config/server");
  const { registerHttpCaching } = await import("../../../src/infra/httpCaching");
  const { discoverDetailsRoute } = await import("../../../src/routes/discover");
  const server = Hapi.server({ routes: serverConfig.routes });
  server.route(discoverDetailsRoute);
  registerHttpCaching(server);

  const tables: Record<string, unknown> = {};
  for (const t of TABLES) tables[t] = await rows(`SELECT * FROM \`${t}\` ORDER BY rowid`);
  const cases = [];
  for (const a of ASKS) {
    const imageCacheGb = a.imageCacheGb ?? 200;
    await saveSetting("imageCacheGb", imageCacheGb);
    const headers = a.headers ?? HOST;
    const res = await server.inject({ method: "GET", url: a.url, headers });
    if (res.statusCode !== 200 && res.statusCode !== 404) throw new Error(`${a.name}: ${res.statusCode} ${res.payload}`);
    const origin = `${headers["x-forwarded-proto"] ?? "http"}://${headers["x-forwarded-host"] ?? headers.host}`;
    cases.push({ name: a.name, url: a.url, origin, imageCacheGb, status: res.statusCode, body: res.payload, cacheControl: res.headers["cache-control"] ?? null });
  }
  if (!cases.some((c) => c.status === 404)) throw new Error("no 404 recorded");
  fs.writeFileSync(path.join(here, "title-details.json"), JSON.stringify({ secret: SECRET, tables, cases }) + "\n");
  console.log(`title-details.json: ${cases.length} cases, ${fs.statSync(path.join(here, "title-details.json")).size} bytes`);
}

main().then(() => process.exit(0), (e) => { console.error(e); process.exit(1); });
