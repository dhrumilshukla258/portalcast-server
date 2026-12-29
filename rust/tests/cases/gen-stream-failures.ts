// Writes rust/tests/cases/stream-failures.json: what Node's broken-stream memory (src/services/StreamFailures.ts) and
// its Admin routes (src/routes/streaming/streamFailures.ts) store and answer, step by step, on a small made-up
// database: failed and played streams over days (attempts in and out of the 24 h window, three real "gone" answers,
// an outage that must hide nothing, live buckets, an override made by hand), then the list, Unhide, Dismiss, the
// early answers of Test, and the nightly purge. Each step records its time, what was asked, the answer and the rows
// of stream_failures, content_overrides and content_cache after it. rust/crates/admin/src/stream_failures.rs must do the same.
// `rust`: where Rust does better than Node on purpose, what it does instead, and why.
// Nothing leaves this process: the network is shut before anything of src/ is loaded. Invented titles and hosts only
// (*.invalid); there is no real provider, account or address.
// Run: node scripts/in-temp.mjs rust/tests/cases/gen-stream-failures.ts
import { settle } from "./provider-stand-in"; // first: from here on no connection leaves this machine
import axios from "axios"; // the instance src/ uses
import fs from "fs";
import http from "http";
import https from "https";
import os from "os";
import path from "path";

const shut = (what: string) => (..._args: any[]) => { throw new Error(`a generator tried to reach the network (${what})`); };
for (const m of [http, https] as any[]) for (const f of ["request", "get"]) m[f] = shut(f);
(globalThis as any).fetch = shut("fetch");
for (const m of ["get", "post", "put", "patch", "delete", "head", "options", "request"]) (axios as any)[m] = shut(`axios.${m}`);

process.env.JWT_SECRET = "test-secret-for-the-stream-failure-cases-only";
process.env.SQLITE_DB_PATH = fs.mkdtempSync(path.join(os.tmpdir(), "pc-gen-stream-failures-"));
process.env.LOG_LEVEL = "fatal";
const here = path.dirname(new URL(import.meta.url).pathname.replace(/^\/([A-Za-z]:)/, "$1"));

// Time is ours: it moves only where a step says.
const RealDate = Date;
const START = RealDate.UTC(2026, 11, 22, 10, 0, 0, 0);
let NOW = START;
class OurDate extends RealDate {
  constructor(...args: any[]) {
    if (args.length) super(...(args as [any]));
    else super(NOW);
  }
  static now() { return NOW; }
}
globalThis.Date = OurDate as DateConstructor;
const MIN = 60_000, HOUR = 3_600_000, DAY = 24 * HOUR;
const stamp = (ms: number) => new RealDate(ms).toISOString().replace("T", " ").replace("Z", " +00:00");

async function main() {
  const { initDB, sequelize } = await import("../../../src/db");
  await initDB();
  const pending = { n: 0 };
  const query = sequelize.query.bind(sequelize) as any;
  (sequelize as any).query = async (...a: any[]) => { pending.n++; try { return await query(...a); } finally { pending.n--; } };
  const rows = async (sql: string) => (await query(sql, { type: "SELECT" })) as Record<string, unknown>[];
  const run = (sql: string, replacements: unknown[] = []) => query(sql, { replacements });

  const { accountOf, recordFailure, recordSuccess, purgeStaleFailures } = await import("../../../src/services/StreamFailures");
  const { hostOf } = await import("../../../src/infra/logSafe");
  const { streamFailureRoutes } = await import("../../../src/routes/streaming/streamFailures");
  const { createJWT } = await import("../../../src/auth/jwt");
  const Hapi = await import("@hapi/hapi");
  const server = Hapi.server();
  server.route(streamFailureRoutes);
  const asAdmin = `Bearer ${createJWT({ role: "admin" }, 3600 * 24 * 365)}`;
  const asUser = `Bearer ${createJWT({ role: "user", userId: 7 }, 3600 * 24 * 365)}`;

  // ── what is in the database before ────────────────────────────────────────────────────
  const at = (ms: number) => stamp(ms);
  await run("INSERT INTO config_profiles (id, name, config, isActive, isEnabled, createdAt, updatedAt) VALUES (1, 'First', '{}', 1, 1, ?, ?), (2, 'Second', '{}', 0, 1, ?, ?)", [at(START), at(START), at(START), at(START)]);
  const override = (key: string, type: string, name: string | null, hidden: number, category: string | null, sort: number | null) =>
    run("INSERT INTO content_overrides (item_key, item_type, display_name, hidden, target_category_id, original_category_id, sort_order, createdAt, updatedAt) VALUES (?, ?, ?, ?, ?, NULL, ?, ?, ?)", [key, type, name, hidden, category, sort, at(START), at(START)]);
  await override("movie_90", "movie", null, 1, null, null);          // hidden by an admin
  await override("movie_13", "movie", "A renamed film", 0, null, null); // renamed, shown
  await override("movie_17", "movie", null, 0, "cat_9", null);       // moved, shown
  const cache = (key: string, profile: number) =>
    run("INSERT INTO content_cache (cacheKey, profileId, response, expiresAt, createdAt, updatedAt) VALUES (?, ?, '[]', ?, ?, ?)", [key, profile, at(START + DAY), at(START), at(START)]);
  for (const profile of [1, 2]) for (const key of [`movies_p${profile}_a`, `movies_p${profile}_b`, `series_p${profile}`, `moviesX${profile}`, `movie_p${profile}`]) await cache(key, profile);

  const TABLES = ["stream_failures", "content_overrides", "content_cache"];
  const dump = async () => {
    const out: Record<string, unknown> = {};
    for (const t of TABLES) out[t] = await rows(`SELECT * FROM \`${t}\` ORDER BY rowid`);
    return out;
  };
  const start = await dump();
  const steps: any[] = [];
  // Only a table that changed since the step before is written; a step without one leaves it as it was.
  let before = JSON.stringify(start);
  const done = async (step: any) => {
    await settle(pending);
    const now = await dump();
    const was = JSON.parse(before);
    const tables: Record<string, unknown> = {};
    for (const t of TABLES) if (JSON.stringify(now[t]) !== JSON.stringify(was[t])) tables[t] = now[t];
    before = JSON.stringify(now);
    steps.push({ ...step, tables });
  };

  const fail = async (name: string, ms: number, meta: any, token: string | null, status: number | null, error: string, url: string | null = null, account?: string) => {
    NOW = START + ms;
    recordFailure(meta, token ?? undefined, status, error, url, account);
    await done({ op: "failed", name, at: NOW, meta, token, status, error, host: hostOf(url), account });
  };
  const play = async (name: string, ms: number, meta: any, token: string | null) => {
    NOW = START + ms;
    recordSuccess(meta, token ?? undefined);
    await done({ op: "succeeded", name, at: NOW, meta, token });
  };
  const ask = async (name: string, ms: number, method: string, url: string, who: string = asAdmin) => {
    NOW = START + ms;
    const res = await server.inject({ method, url, headers: { authorization: who } } as any);
    await done({ op: "route", name, at: NOW, method, url, admin: who === asAdmin, status: res.statusCode, text: res.payload });
    return res;
  };
  const idOf = async (itemType: string, itemId: string, profileId = 1) =>
    (await rows(`SELECT id FROM stream_failures WHERE profileId = ${profileId} AND itemType = '${itemType}' AND itemId = '${itemId}'`))[0]?.id as number;

  const movie = (itemId: string, label: string, extra: any = {}) => ({ itemType: "movie", itemId, profileId: 1, label, category: "Drama", hideable: true, resolve: { id: itemId, series: "0", cmd: "cmd-" + itemId }, ...extra });
  const GONE = "Request failed with status code 404";

  // ── a film the provider no longer has: three different attempts that were told "gone" ─────────
  const m10 = (attemptId: string) => movie("10", "A Quiet Harbour", { attemptId });
  await fail("first attempt, gone", 0, m10("a1"), "a1", 404, GONE, "http://cdn.invalid:8080/movie/user/secret/10.mp4");
  await fail("the same attempt again, gone: not a second strike", MIN, m10("a1"), "a1", 404, GONE, "http://cdn.invalid:8080/movie/user/secret/10.mp4");
  await fail("a second attempt, the portal busy: counts, no strike", 2 * MIN, m10("a2"), "a2", 500, "Failed to generate URL for http://portal.invalid/c/ with a long tail", null);
  await fail("the busy attempt is now answered gone: it becomes a strike", 3 * MIN, m10("a2"), "a2", 410, "Gone", "https://cdn.invalid/10.mp4");
  await fail("a third attempt, gone", 4 * MIN, m10("a3"), "a3", 404, GONE, "http://cdn.invalid:8080/x");
  await fail("a fourth attempt, gone: third strike, hidden", 5 * MIN, m10("a4"), "a4", 404, GONE, "http://cdn.invalid:8080/x");
  await play("a play of a hidden film changes nothing", 6 * MIN, m10("a5"), "a5");
  await fail("a fifth attempt on a hidden film is counted, hidden stays", 7 * MIN, m10("a5"), "a5", 404, GONE, "http://cdn.invalid:8080/x");
  await ask("active: the hidden one is not there", 8 * MIN, "GET", "/api/admin/stream-failures");
  await ask("hidden", 8 * MIN, "GET", "/api/admin/stream-failures?status=hidden");
  await ask("all", 8 * MIN, "GET", "/api/admin/stream-failures?status=all");
  await ask("a status that is not one is active", 8 * MIN, "GET", "/api/admin/stream-failures?status=whatever");
  await ask("an empty status is active", 8 * MIN, "GET", "/api/admin/stream-failures?status=");
  await ask("not an admin", 8 * MIN, "GET", "/api/admin/stream-failures", asUser);
  const id10 = await idOf("movie", "10");
  await ask("unhide: the override made by it is removed", 9 * MIN, "POST", `/api/admin/stream-failures/${id10}/unhide`);
  await ask("unhide again: it was not hidden by this", 9 * MIN, "POST", `/api/admin/stream-failures/${id10}/unhide`);

  // ── an outage: nothing is hidden for what is not "gone" ─────────────────────────────────
  const m11 = (attemptId: string) => movie("11", "The Long Way Home", { attemptId });
  await fail("outage 1", HOUR, m11("b1"), "b1", 503, "Service Unavailable", "http://cdn.invalid/11");
  await fail("outage 2, no answer at all", HOUR + MIN, m11("b2"), "b2", null, "connect ECONNREFUSED http://cdn.invalid/11 refused", "http://cdn.invalid/11");
  await fail("outage 3", HOUR + 2 * MIN, m11("b3"), "b3", 502, "Bad Gateway", "http://cdn.invalid/11");
  await fail("outage 4: four attempts, none hidden", HOUR + 3 * MIN, m11("b4"), "b4", 500, "x".repeat(400), "http://cdn.invalid/11");
  await play("it plays: the count starts again", HOUR + 4 * MIN, m11("b5"), "b5");
  await play("it plays again: nothing to do", HOUR + 5 * MIN, m11("b6"), "b6");

  // ── an item an admin hid by hand: not marked, so not undone ──────────────────────────────
  const m12 = (attemptId: string) => movie("090", "Seen Before", { attemptId });
  await fail("hand hidden, gone 1", 2 * HOUR, m12("c1"), "c1", 404, GONE, "http://cdn.invalid/90");
  await fail("hand hidden, gone 2", 2 * HOUR + MIN, m12("c2"), "c2", 404, GONE, "http://cdn.invalid/90");
  await fail("hand hidden, gone 3: not auto hidden, the override stays as it was", 2 * HOUR + 2 * MIN, m12("c3"), "c3", 404, GONE, "http://cdn.invalid/90");
  await ask("hand hidden: unhide is refused", 2 * HOUR + 3 * MIN, "POST", `/api/admin/stream-failures/${await idOf("movie", "090")}/unhide`);

  // ── an item with a name of its own: only `hidden` goes and comes back ───────────────────────
  const m13 = (attemptId: string) => movie("13", "Renamed Elsewhere", { attemptId });
  for (const [n, ms] of [[1, 3 * HOUR], [2, 3 * HOUR + MIN], [3, 3 * HOUR + 2 * MIN]] as const) await fail(`renamed film, gone ${n}`, ms, m13(`d${n}`), `d${n}`, 404, GONE, "http://cdn.invalid/13");
  await ask("renamed film: unhide keeps the name", 3 * HOUR + 3 * MIN, "POST", `/api/admin/stream-failures/${await idOf("movie", "13")}/unhide`);
  const m17 = (attemptId: string) => movie("17", "Moved Away", { attemptId });
  for (const [n, ms] of [[1, 3 * HOUR + 10 * MIN], [2, 3 * HOUR + 11 * MIN], [3, 3 * HOUR + 12 * MIN]] as const) await fail(`moved film, gone ${n}`, ms, m17(`e${n}`), `e${n}`, 404, GONE, "http://cdn.invalid/17");
  await ask("moved film: unhide keeps the move", 3 * HOUR + 13 * MIN, "POST", `/api/admin/stream-failures/${await idOf("movie", "17")}/unhide`);

  // ── the 24 h window ───────────────────────────────────────────────────────────────────
  const m14 = (attemptId: string) => movie("14", "Window Seat", { attemptId });
  await fail("window: gone 1", 4 * HOUR, m14("f1"), "f1", 404, GONE, "http://cdn.invalid/14");
  await fail("window: gone 2, 23 h later", 27 * HOUR, m14("f2"), "f2", 404, GONE, "http://cdn.invalid/14");
  await fail("window: gone 3, 25 h after the last: the count starts again", 52 * HOUR, m14("f3"), "f3", 404, GONE, "http://cdn.invalid/14");
  await fail("window: gone 4", 52 * HOUR + MIN, m14("f4"), "f4", 404, GONE, "http://cdn.invalid/14");

  // ── more than ten attempts are remembered as the last ten ──────────────────────────────
  const m18 = (attemptId: string) => movie("18", "Many Tries", { attemptId, hideable: false });
  for (let n = 1; n <= 12; n++) await fail(`many tries ${n}`, 5 * HOUR + n * MIN, m18(`g${n}`), `g${n}`, n % 2 ? 404 : 500, GONE, "http://cdn.invalid/18");
  await fail("many tries: the file id was not verified, never hidden, even when told it is", 5 * HOUR + 20 * MIN, m18("g13"), "g13", 404, GONE, "http://cdn.invalid/18");
  await fail("many tries: the app says now it is a listed id", 5 * HOUR + 21 * MIN, m18("g14"), "g14", 404, GONE, "http://cdn.invalid/18");
  await fail("many tries: and the list's id is checked: hidden", 5 * HOUR + 22 * MIN, { ...m18("g15"), hideable: true }, "g15", 404, GONE, "http://cdn.invalid/18");

  // ── episodes and live channels are only recorded ──────────────────────────────────────
  const ep = (attemptId: string) => ({ itemType: "episode", itemId: "501", profileId: 1, label: "A Series S1E2", category: "Series", hideable: true, attemptId, resolve: { id: "501", series: "9", cmd: "cmd-501" } });
  for (const n of [1, 2, 3, 4]) await fail(`episode, gone ${n}`, 6 * HOUR + n * MIN, ep(`h${n}`), `h${n}`, 404, GONE, "http://cdn.invalid/e");
  const live = { itemType: "live", itemId: "ch7", profileId: 1, label: "News Seven", category: "News", resolve: { cmd: "live-cmd-7" } };
  await fail("live, first bucket", 7 * HOUR, live, "t1", 500, "Failed to generate URL", null);
  await fail("live, the same bucket", 7 * HOUR + MIN, live, "t1", 500, "Failed to generate URL", null);
  await fail("live, ten minutes later", 7 * HOUR + 11 * MIN, live, "t1", 500, "Failed to generate URL", null);
  await play("live plays", 7 * HOUR + 12 * MIN, live, "t1");
  await fail("live fails again at once: a live failure after a play counts", 7 * HOUR + 12 * MIN + 1000, live, "t1", 500, "Failed to generate URL", null);
  await play("live plays again", 7 * HOUR + 25 * MIN, live, "t1");

  // ── the profile is the active one when the token has none; two profiles keep their own rows ──
  const noProfile = (attemptId: string) => ({ itemType: "movie", itemId: "20", label: "Unprofiled", attemptId });
  await fail("no profile in the token: the active one", 8 * HOUR, noProfile("i1"), "i1", 404, GONE, null);
  await fail("another profile, the same film", 8 * HOUR + MIN, { ...movie("20", "Unprofiled", { attemptId: "i2" }), profileId: 2 }, "i2", 404, GONE, "http://cdn.invalid/20");
  await fail("profile 0 is a profile", 8 * HOUR + 2 * MIN, { ...movie("21", "Zero", { attemptId: "i3" }), profileId: 0 }, "i3", 404, GONE, "http://cdn.invalid/21");
  await fail("no attempt id: the token is the attempt", 8 * HOUR + 3 * MIN, { itemType: "movie", itemId: "22", profileId: 1 }, "tok22", 404, GONE, null);
  await fail("no attempt id and no token", 8 * HOUR + 4 * MIN, { itemType: "movie", itemId: "23", profileId: 1 }, null, 404, GONE, null);
  await fail("an item id that is a number only after parseInt, and a file name", 8 * HOUR + 5 * MIN, movie("7abc", "Odd Id", { attemptId: "j1" }), "j1", 404, GONE, null);
  await fail("a name is not replaced by an empty one", 8 * HOUR + 6 * MIN, movie("7abc", "", { attemptId: "j2", category: "", resolve: { id: "7abc", series: "0" } }), "j2", 404, GONE, null);
  await fail("nothing to count: no item", 8 * HOUR + 7 * MIN, { itemType: "movie" }, "k1", 404, GONE, null);

  // ── dismiss ─────────────────────────────────────────────────────────────────────────────
  const id14 = await idOf("movie", "14");
  await ask("dismiss", 9 * HOUR, "DELETE", `/api/admin/stream-failures/${id14}`);
  await ask("a dismissed one is not in the list", 9 * HOUR, "GET", "/api/admin/stream-failures");
  await fail("a new failure opens it again", 9 * HOUR + MIN, m14("f9"), "f9", 500, "Server Error", "http://cdn.invalid/14");
  await ask("dismiss one that is not there", 9 * HOUR + 2 * MIN, "DELETE", "/api/admin/stream-failures/99999");
  for (const bad of ["abc", "0", "-3", "1.5", "1e1"]) await ask(`an id that is no id: ${JSON.stringify(bad)}`, 9 * HOUR + 3 * MIN, "DELETE", `/api/admin/stream-failures/${bad}`);
  await ask("unhide of one that is not there", 9 * HOUR + 4 * MIN, "POST", "/api/admin/stream-failures/99999/unhide");
  await ask("test of one that is not there", 9 * HOUR + 4 * MIN, "POST", "/api/admin/stream-failures/99999/test");
  await ask("test by a user who is no admin", 9 * HOUR + 4 * MIN, "POST", `/api/admin/stream-failures/${id14}/test`, asUser);

  // ── Test: the answers that need no provider ────────────────────────────────────────
  const idOther = await idOf("movie", "20", 2);
  await ask("test: the item is of a profile that is not active", 10 * HOUR, "POST", `/api/admin/stream-failures/${idOther}/test`);

  // ── the nightly clean-up: 30 days, never a hidden title ──────────────────────────────
  NOW = START + 40 * DAY;
  await run("UPDATE stream_failures SET updatedAt = ? WHERE itemId = '10'", [at(START + 5 * DAY)]);
  const removed = await purgeStaleFailures();
  await done({ op: "purge", name: "everything older than 30 days goes, a hidden one stays", at: NOW, removed });

  // ── a file that is not known to be the film's: noted, no strike ───────────────────────────
  const m30 = (attemptId: string) => movie("30", "Shown Again", { attemptId, hideable: false });
  for (const n of [1, 2, 3]) await fail(`not verified, gone ${n}`, 41 * DAY + n * MIN, m30(`l${n}`), `l${n}`, 404, GONE, "http://cdn.invalid/30");
  await fail("verified now, but this failure is an outage", 41 * DAY + 10 * MIN, { ...m30("l4"), hideable: true }, "l4", 503, "Service Unavailable at rtsp://u:pw@cdn.invalid/30?token=t", "http://cdn.invalid/30");
  await fail("verified, gone: the first strike", 41 * DAY + 11 * MIN, { ...m30("l5"), hideable: true }, "l5", 404, GONE, "http://cdn.invalid/30");

  // ── two accounts: one alone hides nothing for the other ────────────────────────────────
  const sql = "INSERT INTO users (id, email, role, isActive, createdAt, updatedAt) VALUES (21, 'a@x.invalid', 'user', 1, '', ''), (22, 'b@x.invalid', 'user', 1, '', '')";
  await run(sql);
  await done({ op: "sql", name: "two active accounts", at: NOW, sql });
  const m40 = (attemptId: string) => movie("40", "Two Of Us", { attemptId });
  const [a, b] = [accountOf("a@x.invalid"), accountOf("b@x.invalid")];
  for (const n of [1, 2, 3, 4]) await fail(`one account, gone ${n}`, 42 * DAY + n * MIN, m40(`t${n}`), `t${n}`, 404, GONE, "http://cdn.invalid/40", a);
  await fail("the other account, busy: no strike", 42 * DAY + 5 * MIN, m40("t5"), "t5", 500, "busy", null, b);
  await fail("the other account, gone: hidden", 42 * DAY + 6 * MIN, m40("t5"), "t5", 404, GONE, "http://cdn.invalid/40", b);

  const text = JSON.stringify({ start, steps }) + "\n";
  fs.writeFileSync(path.join(here, "stream-failures.json"), text);
  console.log(`stream-failures.json: ${steps.length} steps, ${text.length} bytes`);
}

main().then(() => process.exit(0), (e) => { console.error(e); process.exit(1); });
