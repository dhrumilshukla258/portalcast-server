// Writes rust/tests/cases/progress.json: whole answers of GET /api/user/progress from Node's own
// route (src/routes/account/user.ts, with the viewer store, content/progressMirror.ts and
// titleRows behind it), signed in with a real token, on a temp database (the catalogSnapshot
// setting is off, so titleRows reads the database). The tables Rust reads are dumped once;
// each case records the status and body, and `leftToNode` where Rust must not answer.
// Run: node scripts/in-temp.mjs rust/tests/cases/gen-progress.ts
import fs from "fs";
import os from "os";
import path from "path";

const SECRET = "test-secret-for-the-route-parity-cases-only-9876543210";
process.env.JWT_SECRET = SECRET;
process.env.SQLITE_DB_PATH = fs.mkdtempSync(path.join(os.tmpdir(), "pc-gen-progress-"));
const here = path.dirname(new URL(import.meta.url).pathname.replace(/^\/([A-Za-z]:)/, "$1"));

const AT = "2026-12-22 10:00:00.000 +00:00";
const stamp = (secondsAgo: number) =>
  new Date(Date.parse("2026-12-22T10:00:00.000Z") - secondsAgo * 1000 - 7).toISOString().replace("T", " ").replace("Z", " +00:00");
const js = (o: unknown) => JSON.stringify(o);
const HOST = { host: "tv.example.invalid:3000" };
const OTHER = { ...HOST, "x-forwarded-proto": "https", "x-forwarded-host": "play.example.invalid" };
const TABLES = ["user_progress", "content_meta", "local_items", "media_files"];
const BS = "\\";

interface P { media: string; progress?: number | null; completed?: number | null; meta?: unknown; age: number; profile?: number }
const SHOT_PORTAL = "http://portal.invalid/stalker_portal/screenshots/1.jpg";
const SHOT_TMDB = "https://image.tmdb.org/t/p/w500/shot1234.jpg";
const SHOT_OWN = "https://old.example.invalid/api/images/proxy?u=abc&s=def";
const SHOT_CACHED = "https://old.example.invalid/api/images/tmdb/w500/abcd1234.jpg";

const VIEWERS: Record<number, P[]> = {
  // Everything the route branches on.
  1: [
    { media: "1", progress: 120.5, completed: 0, age: 100, meta: { catalogId: "movie_1", type: "movie", timestamp: 100, screenshot_uri: SHOT_PORTAL, title: "One" } },
    { media: "2", progress: 3000, completed: 1, age: 90, meta: { catalogId: "movie_2", type: "movie", timestamp: 200, screenshot_uri: SHOT_TMDB, progressPercent: 33.333333333333336 } },
    { media: "4", progress: null, completed: null, age: 80, meta: { catalogId: "movie_4", screenshot_uri: SHOT_OWN, timestamp: "300" } },
    { media: "5", progress: 7, completed: 0, age: 70, meta: { catalogId: "movie_5", screenshot_uri: "", extra: { "10": "a", "2": "b", z: [1, 2.5, -0, "x", null, true] } } },
    { media: "6", progress: 1, completed: 0, age: 60, meta: { catalogId: "movie_6", screenshot_uri: SHOT_CACHED, timestamp: 5 } },
    { media: "7", progress: 1, completed: 0, age: 50, meta: { catalogId: "series_7", type: "series", mediaId: "7", timestamp: 50 } },
    { media: "ep1", progress: 1, completed: 0, age: 40, meta: { catalogId: "series_7", type: "series", mediaId: "7", episode: 1, timestamp: 400 } },
    { media: "8", progress: 1, completed: 0, age: 35, meta: { type: "series", mediaId: "8", timestamp: 10, catalogId: "movie_8" } }, // catalogId of the other kind
    { media: "ch1", progress: 1, completed: 0, age: 30, meta: { type: "tv", title: "News", catalogId: "movie_1", screenshot_uri: SHOT_PORTAL } },
    { media: "9", progress: 1, completed: 0, age: 29, meta: { is_series: "1", mediaId: "9" } },
    { media: "10", progress: 1, completed: 0, age: 28, meta: { is_series: 1, mediaId: 10, timestamp: 1 } },
    { media: "11", progress: 1, completed: 0, age: 27, meta: { is_series: true, timestamp: true } },
    { media: "12", progress: 1, completed: 0, age: 26, meta: { is_series: "yes", type: "" } },
    { media: "13", progress: 1, completed: 0, age: 25, meta: { type: "other", catalogId: "movie_13" } },
    { media: "L5", progress: 9, completed: 0, age: 24, meta: { catalogId: "movie_L5", timestamp: 900 } },
    { media: "dup", progress: 9, completed: 0, age: 23, meta: { catalogId: "movie_1", timestamp: 1000 } }, // another row of a mirrored title
    { media: "é", progress: 2, completed: 0, age: 22, meta: { title: "Café   \"q\" \u0001", catalogId: "movie_none" } },
    { media: "Z", progress: 2, completed: 0, age: 22, meta: null },
    { media: "a", progress: 2, completed: 0, age: 21, meta: "{bad json" },
    { media: "b", progress: 2, completed: 0, age: 20, meta: JSON.stringify(js({ catalogId: "movie_1", title: "double" })) }, // double encoded: text
    { media: "c", progress: 2, completed: 0, age: 19, meta: "[1,2,{\"a\":1}]" },
    { media: "d", progress: 2, completed: 0, age: 18, meta: "5" },
    { media: "f", progress: 2, completed: 0, age: 17, meta: "true" },
    { media: "g", progress: 2, completed: 0, age: 16, meta: "{}" },
    { media: "h", progress: 2, completed: 0, age: 15, meta: ` { "catalogId" : "movie_4" , "n" : 1.0 , "m": 12345678901234567890, "k": 0.000001, "big": 123456789012345680000 } ` },
    { media: "i", progress: 2, completed: 0, age: 14, meta: `{"a":1,"a":2,"${BS}u00e9":"${BS}ud83d${BS}ude00","${BS}n":"${BS}t${BS}/"}` },
  ],
  2: [],
  3: [
    { media: "p2a", progress: 4, completed: 0, age: 10, profile: 2, meta: { catalogId: "movie_2", timestamp: 1, screenshot_uri: SHOT_PORTAL } },
    { media: "p2b", progress: 4, completed: 0, age: 11, profile: 1, meta: { catalogId: "movie_5" } },
  ],
  4: [{ media: "x", progress: 1, completed: 0, age: 1, meta: { catalogId: "movie_art", screenshot_uri: "ok" } }], // art that is a local-library marker
  5: [{ media: "x", progress: 1, completed: 0, age: 1, meta: `{"title":"${BS}ud800"}` }],
  6: [{ media: "x", progress: 1, completed: 0, age: 1, meta: `{"big":1e21,"small":1e-7}` }],
  7: [{ media: "x", progress: 1, completed: 0, age: 1, meta: { screenshot_uri: "local-art:12:poster:3" } }],
};
// Users whose answer Rust leaves to Node.
const LEFT = new Set([5, 6]);

interface Title { id: string; group: string | null; hd?: string | null; sd?: string | null }
const TITLES: Title[] = [
  { id: "movie_1", group: "gA", hd: "https://image.tmdb.org/t/p/original/hd1234.jpg", sd: "https://image.tmdb.org/t/p/w500/sd1234.jpg" },
  { id: "movie_2", group: "gA", sd: "http://portal.invalid/art/b2.jpg" },
  { id: "movie_3", group: "gA", hd: "" },
  { id: "movie_4", group: "gB", hd: null, sd: null },
  { id: "movie_5", group: null, hd: "https://image.tmdb.org/t/p/w1280/hd5555.jpg" },
  { id: "movie_6", group: "", sd: "/relative/art.jpg" },
  { id: "series_7", group: "gS", sd: "https://image.tmdb.org/t/p/w780/s7s7s7.jpg" },
  { id: "series_8", group: "gS" },
  { id: "series_9", group: "gS" },
  { id: "movie_8", group: "gB" },
  { id: "movie_L5", group: "gL" },
  { id: "movie_L6", group: "gL" },
  { id: "movie_L7", group: "gL" },
  { id: "movie_L", group: "gL" },
  { id: "movie_art", group: null, sd: "local-art:7:backdrop:1" },
  { id: "movie_13", group: "gB" },
];

async function main() {
  const { initDB, sequelize } = await import("../../../src/db");
  await initDB();
  const { loadSettings, saveSetting } = await import("../../../src/config/settings");
  await loadSettings();
  await saveSetting("catalogSnapshot", false);
  const run = (sql: string, replacements: unknown[] = []) => sequelize.query(sql, { replacements });
  const rows = async (sql: string) => (await sequelize.query(sql))[0] as Record<string, unknown>[];

  for (const t of TITLES) {
    await run("INSERT INTO content_meta (id, type, name, groupKey, backdrop, backdropHd, createdAt, updatedAt) VALUES (?, ?, ?, ?, ?, ?, ?, ?)",
      [t.id, t.id.startsWith("series") ? "series" : "movie", t.id, t.group, t.sd ?? null, t.hd ?? null, AT, AT]);
  }
  for (const id of [5, 6, 7]) await run("INSERT INTO local_items (id, libraryId, kind, createdAt, updatedAt) VALUES (?, 1, 'movie', ?, ?)", [id, AT, AT]);
  await run("INSERT INTO media_files (id, itemId, createdAt, updatedAt) VALUES (11, 5, ?, ?), (12, 6, ?, ?), (13, 6, ?, ?), (14, 7, ?, ?)", [AT, AT, AT, AT, AT, AT, AT, AT]);
  await run("UPDATE media_files SET missingSince = ? WHERE id = 13", [AT]);
  for (const [user, list] of Object.entries(VIEWERS)) {
    for (const r of list) {
      const meta = r.meta === undefined || r.meta === null ? null : typeof r.meta === "string" ? r.meta : js(r.meta);
      await run("INSERT INTO user_progress (userId, profileId, mediaId, progress, completed, meta, createdAt, updatedAt) VALUES (?, ?, ?, ?, ?, ?, ?, ?)",
        [Number(user), r.profile ?? 1, r.media, r.progress ?? null, r.completed ?? null, meta, stamp(r.age + 5000), stamp(r.age)]);
    }
  }

  const Hapi = await import("@hapi/hapi");
  const { userRoutes } = await import("../../../src/routes/account/user");
  const { createJWT } = await import("../../../src/auth/jwt");
  const server = Hapi.server();
  server.route(userRoutes.filter((r) => r.path === "/api/user/progress" && r.method === "GET"));

  const asks: { name: string; user: number; imageCacheGb?: number; headers?: Record<string, string>; activeProfile?: number }[] = [
    { name: "a viewer with everything", user: 1 },
    { name: "image cache off", user: 1, imageCacheGb: 0 },
    { name: "another origin", user: 1, headers: OTHER },
    { name: "no rows", user: 2 },
    { name: "a viewer with no rows at all", user: 99 },
    { name: "profile 1 of a viewer on two", user: 3 },
    { name: "the active profile is 2", user: 3, activeProfile: 2 },
    { name: "an active profile that holds nothing of this viewer", user: 1, activeProfile: 5 },
    { name: "local-library art", user: 4 },
    { name: "a lone surrogate in meta", user: 5 },
    { name: "numbers JavaScript writes with an exponent", user: 6 },
    { name: "a local-library screenshot", user: 7 },
  ];
  const tables: Record<string, unknown> = {};
  for (const t of TABLES) tables[t] = await rows(`SELECT * FROM \`${t}\` ORDER BY rowid`);
  const cases = [];
  for (const a of asks) {
    const imageCacheGb = a.imageCacheGb ?? 200;
    await saveSetting("imageCacheGb", imageCacheGb);
    await run("DELETE FROM config_profiles");
    if (a.activeProfile) await run("INSERT INTO config_profiles (id, name, isActive, createdAt, updatedAt) VALUES (?, 'p', 1, ?, ?)", [a.activeProfile, AT, AT]);
    const headers = { ...(a.headers ?? HOST), authorization: `Bearer ${createJWT({ userId: a.user, email: "a@example.invalid", role: "user" }, 3600)}` };
    const res = await server.inject({ method: "GET", url: "/api/user/progress", headers });
    if (res.statusCode !== 200) throw new Error(`${a.name}: ${res.statusCode} ${res.payload}`);
    const origin = `${(a.headers ?? HOST)["x-forwarded-proto"] ?? "http"}://${(a.headers ?? HOST)["x-forwarded-host"] ?? (a.headers ?? HOST).host}`;
    cases.push({ name: a.name, user: a.user, origin, imageCacheGb, activeProfile: a.activeProfile ?? null, leftToNode: LEFT.has(a.user), body: res.payload });
  }
  const file = path.join(here, "progress.json");
  fs.writeFileSync(file, JSON.stringify({ secret: SECRET, tables, cases }) + "\n");
  console.log(`progress.json: ${cases.length} cases, ${fs.statSync(file).size} bytes`);
  console.log(cases[0].body.slice(0, 600));
  console.log(cases.map((c) => `${c.name}: ${c.body.length}`).join("\n"));
}

main().then(() => process.exit(0), (e) => { console.error(e); process.exit(1); });
