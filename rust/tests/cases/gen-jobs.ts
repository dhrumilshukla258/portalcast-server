// Writes rust/tests/cases/jobs.json: what Node's own code gives for the jobs Rust has taken over
// (rust/crates/base/src/local_time.rs, jobs.rs, integrity.rs, poster_prefill.rs):
//  - zones: the next due time of a daily job (src/services/jobs.ts registerJob / nextDueFor, through the
//    process's TZ) for 13 zones, around both clock changes of 2025-2028, in half-hour and 45-minute zones,
//    and for a wrong zone name (UTC). Each zone is given as the changes ICU has for it (seconds, offset),
//    so Rust rebuilds the zone from them; where the system has the zone file, Rust checks that too.
//  - list: what listJobs shows for the seven daily jobs (names, labels and hours read from src/server.ts), fresh,
//    after one that said something and after one that failed.
//  - integrity: the real runIntegrityCheck on temp databases: rows before and after, summary, report.
//  - prefill: the real prefillCardPosters with a stand-in for TMDB: what was asked, what is in the folder.
// Nothing leaves this machine (axios is given a stand-in). Run: node scripts/in-temp.mjs rust/tests/cases/gen-jobs.ts
import fs from "node:fs";
import os from "node:os";
import path from "node:path";
import { createRequire } from "node:module";
import { fileURLToPath } from "node:url";

const here = path.dirname(fileURLToPath(import.meta.url));
const DATA = fs.mkdtempSync(path.join(os.tmpdir(), "pc-gen-jobs-"));
process.env.SQLITE_DB_PATH = DATA;
process.env.JWT_SECRET = "jobs-cases-secret-".repeat(3) + Math.random().toString(36).slice(2);
process.env.LOG_LEVEL = "fatal";
for (const name of ["PORTALCAST_FRONT_TOKEN", "PORTALCAST_CONTROL_SOCKET", "PORTALCAST_CONTROL_PORT"]) delete process.env[name];
process.env.HTTP_PROXY = process.env.HTTPS_PROXY = "http://127.0.0.1:1";

const RealDate = Date;
let clock = RealDate.UTC(2025, 11, 22, 10, 0, 0);
class FakeDate extends RealDate {
  constructor(...args: any[]) { if (args.length === 0) super(clock); else super(...(args as [any])); }
  static now() { return clock; }
}
(globalThis as any).Date = FakeDate;

const HOUR = 3_600_000;
const wait = (ms: number) => new Promise((r) => setTimeout(r, ms));

async function main() {
  const { registerJob, listJobs, runJobNow } = await import("../../../src/services/jobs");

  // ---- the seven daily jobs as server.ts registers them ---------------------------------------------
  const source = fs.readFileSync(path.join(here, "../../../src/server.ts"), "utf8");
  const defs = [...source.matchAll(/registerJob\(\{\s*name: "([^"]+)",\s*label: "([^"]+)",\s*dailyAtHour: (\d+)/g)]
    .map((m) => ({ name: m[1], label: m[2], hour: Number(m[3]) }))
    .filter((d) => ["backup", "integrity", "library-scan", "image-cache", "poster-prefill", "people", "page-cache"].includes(d.name));
  if (defs.length !== 7) throw new Error(`found ${defs.length} of the seven jobs in server.ts`);

  // ---- list ----------------------------------------------------------------------------------
  process.env.TZ = "UTC";
  let behaviour: Record<string, () => Promise<string | void>> = {};
  for (const d of defs) registerJob({ name: d.name, label: d.label, dailyAtHour: d.hour, run: () => behaviour[d.name]() });
  const names = defs.map((d) => d.name);
  const mine = () => listJobs().filter((j) => names.includes(j.name));
  const fresh = mine();
  const iso = (ms: number) => new RealDate(ms).toISOString();
  const runs: unknown[] = [];
  const step = async (name: string, at: number, endAt: number, outcome: { result?: string; error?: string }) => {
    clock = at;
    behaviour[name] = async () => { clock = endAt; if (outcome.error) throw new Error(outcome.error); return outcome.result; };
    runJobNow(name);
    for (let i = 0; i < 100 && listJobs().find((j) => j.name === name)!.running !== false; i++) await wait(5);
    for (let i = 0; i < 100 && !listJobs().find((j) => j.name === name)!.lastEnd; i++) await wait(5);
    const item = listJobs().find((j) => j.name === name)!;
    runs.push({ name, start: iso(at), end: iso(endAt), result: outcome.result ?? null, error: outcome.error ?? null, item });
  };
  const AT = RealDate.UTC(2025, 11, 22, 10, 5, 0);
  await step("backup", AT, AT + 60_000, { result: "7.0 MB in 1.0 s, checked, 2 old backup(s) removed" });
  await step("integrity", AT + 5 * 60_000, AT + 6 * 60_000, { error: "x".repeat(400) });
  const list = { start: iso(RealDate.UTC(2025, 11, 22, 10, 0, 0)), fresh, runs };

  // ---- zones ---------------------------------------------------------------------------------
  const ZONES = ["Europe/London", "America/New_York", "Europe/Berlin", "Australia/Sydney", "Australia/Lord_Howe", "Pacific/Auckland",
    "America/St_Johns", "America/Santiago", "Asia/Kolkata", "Asia/Kathmandu", "Asia/Tokyo", "UTC", "Foo/Bar"];
  const offsetAt = (sec: number) => -new RealDate(sec * 1000).getTimezoneOffset() * 60;
  const zones: unknown[] = [];
  let answered = 0, counter = 0;
  for (const name of ZONES) {
    process.env.TZ = name;
    if (name === "Foo/Bar" && offsetAt(1_750_000_000) !== 0) throw new Error("a wrong TZ is not UTC in this Node");
    const from = Math.floor(RealDate.UTC(2024, 0, 1) / 1000), to = Math.floor(RealDate.UTC(2030, 0, 1) / 1000);
    const before = offsetAt(from);
    const changes: [number, number][] = [];
    for (let t = from; t < to; t += 6 * 3600) {
      if (offsetAt(t + 6 * 3600) === offsetAt(t)) continue;
      let lo = t, hi = t + 6 * 3600; // offset(lo) is the old one, offset(hi) the new one
      while (hi - lo > 1) { const mid = Math.floor((lo + hi) / 2); if (offsetAt(mid) === offsetAt(lo)) lo = mid; else hi = mid; }
      changes.push([hi, offsetAt(hi)]);
    }
    const froms: number[] = [];
    const inWindow = changes.filter(([t]) => t * 1000 >= RealDate.UTC(2025, 0, 1) && t * 1000 < RealDate.UTC(2029, 0, 1));
    for (const [t] of inWindow) for (const k of [-30, -3, -1, 0, 1, 3, 30]) froms.push(t * 1000 + k * HOUR);
    if (!inWindow.length) for (let i = 0; i < 40; i++) froms.push(RealDate.UTC(2025, 0, 1) + i * 9 * 24 * HOUR + i * 37 * 60_000);
    const cases: [number, number, number][] = [];
    for (const at of froms) {
      for (const hour of [0, 1, 2, 3, 4, 5]) {
        clock = at;
        const job = `z${counter++}`;
        registerJob({ name: job, label: job, dailyAtHour: hour, run: async () => {} });
        const item = listJobs().at(-1)!;
        cases.push([hour, at, new RealDate(item.nextDue).getTime()]);
      }
    }
    answered += cases.length;
    zones.push({ name, before, changes, cases });
  }

  // ---- the data check and the pre-fill need the database ---------------------------------------
  const { initDB, sequelize } = await import("../../../src/db");
  await initDB();
  const { loadSettings } = await import("../../../src/config/settings");
  await loadSettings();
  const q = (sql: string, replacements: unknown[] = []) => sequelize.query(sql, { replacements }) as Promise<any>;
  const rows = async (t: string) => (await sequelize.query(`SELECT * FROM \`${t}\` ORDER BY rowid`, { type: "SELECT" as any })) as any[];
  const TABLES = ["content_meta", "content_genres", "content_countries", "content_themes", "people", "title_people"];
  const dump = async () => Object.fromEntries(await Promise.all(TABLES.map(async (t) => [t, await rows(t)])));
  await q("PRAGMA foreign_keys = OFF");

  const { runIntegrityCheck, lastIntegrity } = await import("../../../src/services/integrity");
  const when = "2025-12-22 10:00:00.000 +00:00";
  const meta = (id: string, tmdbId: number | null, groupKey: string | null) =>
    q("INSERT INTO content_meta (id, type, name, tmdbId, groupKey, isRepresentative, createdAt, updatedAt) VALUES (?, 'movie', ?, ?, ?, 1, ?, ?)", [id, `Title ${id}`, tmdbId, groupKey, when, when]);
  const tag = (table: string, contentId: string, value: string) => q(`INSERT INTO ${table} (contentId, value, isRepresentative) VALUES (?, ?, 1)`, [contentId, value]);
  const person = (id: number, tmdb: number | null, name: string) => q("INSERT INTO people (id, tmdbPersonId, name) VALUES (?, ?, ?)", [id, tmdb, name]);
  const credit = (key: string, personId: number, kind: string, role: string | null, order: number) =>
    q("INSERT INTO title_people (titleKey, personId, kind, role, sortOrder) VALUES (?, ?, ?, ?, ?)", [key, personId, kind, role, order]);
  const indexes = (await q("SELECT name FROM sqlite_master WHERE type = 'index' AND sql IS NOT NULL AND name LIKE 'idx_%' AND tbl_name IN ('content_genres','content_countries','content_themes','title_people')"))[0] as { name: string }[];
  const dropIndexes = async () => { for (const { name } of indexes) await q(`DROP INDEX IF EXISTS \`${name}\``); };

  const SCENES: { name: string; asked: boolean; repeats?: boolean; fill: () => Promise<void> }[] = [
    { name: "nothing wrong", asked: false, fill: async () => {
      await meta("movie_1", 10, "g1"); await tag("content_genres", "movie_1", "Drama"); await tag("content_countries", "movie_1", "US"); await person(1, 5, "Jane Doe"); await credit("movie:10", 1, "cast", null, 0);
    } },
    { name: "orphan tags", asked: true, fill: async () => {
      await meta("movie_1", 10, "g1"); await tag("content_genres", "movie_1", "Drama"); await tag("content_genres", "gone_1", "Drama"); await tag("content_countries", "gone_2", "US"); await tag("content_themes", "gone_3", "Dark");
    } },
    { name: "repeats the indexes would have stopped", asked: false, repeats: true, fill: async () => {
      await meta("movie_1", 10, "g1"); await tag("content_genres", "movie_1", "Drama"); await tag("content_genres", "movie_1", "Drama"); await tag("content_themes", "movie_1", "Dark"); await tag("content_themes", "movie_1", "Dark");
      await person(1, 5, "Jane Doe"); await credit("movie:10", 1, "cast", "Mia", 0); await credit("movie:10", 1, "cast", "Mia", 1); await credit("movie:10", 1, "cast", null, 2); await credit("movie:10", 1, "cast", null, 3);
    } },
    { name: "a person without a TMDB id", asked: true, fill: async () => {
      await meta("movie_1", 10, "g1"); await person(1, 5, "Jane Doe"); await person(2, null, "Jane Doe"); await person(3, null, "Cher"); await person(4, null, "Max Pain"); await person(5, 9, "Max Pain"); await person(6, 10, "Max Pain");
      await credit("movie:10", 2, "cast", "Mia", 0); await credit("movie:10", 3, "cast", null, 1); await credit("movie:11", 4, "director", null, 0);
    } },
    { name: "everything at once, and titles kept apart", asked: true, repeats: true, fill: async () => {
      await meta("movie_1", 10, "g1"); await meta("movie_2", 10, "g2"); await meta("movie_3", 11, null); await meta("movie_4", 11, null);
      await tag("content_genres", "movie_1", "Drama"); await tag("content_genres", "movie_1", "Drama"); await tag("content_genres", "gone", "Drama");
      await person(1, 5, "Jane Doe"); await person(2, null, "Jane Doe"); await credit("movie:10", 2, "cast", "Mia", 0); await credit("movie:10", 2, "cast", "Mia", 1);
    } },
  ];
  const integrity: unknown[] = [];
  for (const scene of SCENES) {
    for (const t of TABLES) await q(`DELETE FROM \`${t}\``);
    if (scene.repeats) await dropIndexes();
    await scene.fill();
    const before = await dump();
    clock = RealDate.UTC(2025, 11, 22, 10, 0, 0);
    const summary = await runIntegrityCheck();
    const report = { ...lastIntegrity()! } as any;
    report.at = null;
    const after = await dump();
    integrity.push({ name: scene.name, asked: scene.asked, before, after, summary, report, repaired: report.repaired });
  }

  // ---- the pre-fill ------------------------------------------------------------------------------
  const { default: axios } = await import("axios");
  const { prefillCardPosters } = await import("../../../src/content/posterPrefill");
  const { imageCacheFolder } = await import("../../../src/content/imageCache");
  const T = "https://image.tmdb.org/t/p/w342";
  const HAS = ["fileAAAA1.jpg", "fileDDDD4.png", "fileEEEE5.jpg"];
  const posters: [string, string | null, number][] = [
    [`${T}/fileAAAA1.jpg`, "2025-12-20 10:00:00.000 +00:00", 1], [`${T}/fileBBBB2.jpg`, "2025-12-19 10:00:00.000 +00:00", 1], [`${T}/fileCCCC3.jpg`, "2025-12-18 10:00:00.000 +00:00", 1],
    [`${T}/ab.jpg`, "2025-12-17 10:00:00.000 +00:00", 1], [`${T}/UPPER55.JPG`, "2025-12-16 10:00:00.000 +00:00", 1], [`${T}/x/y.jpg`, "2025-12-15 10:00:00.000 +00:00", 1],
    ["HTTPS://IMAGE.TMDB.ORG/T/P/W342/fileDDDD4.png", "2025-12-14 10:00:00.000 +00:00", 1], [`${T}/fileFFFF6.jpg`, "2025-12-13 10:00:00.000 +00:00", 0],
    [`${T}/fileEEEE5.jpg`, null, 1], ["http://portal.invalid/p.jpg", "2025-12-12 10:00:00.000 +00:00", 1],
  ];
  for (const t of TABLES) await q(`DELETE FROM \`${t}\``);
  let n = 0;
  for (const [poster, enrichedAt, rep] of posters) {
    await q("INSERT INTO content_meta (id, type, name, poster, enrichedAt, isRepresentative, createdAt, updatedAt) VALUES (?, 'movie', ?, ?, ?, ?, ?, ?)", [`movie_${++n}`, `P${n}`, poster, enrichedAt, rep, when, when]);
  }
  const folder = imageCacheFolder();
  fs.mkdirSync(path.join(folder, "w500"), { recursive: true });
  fs.writeFileSync(path.join(folder, "w500", "fileBBBB2.jpg"), "x");
  const asked: string[] = [];
  const adapter = async (config: any) => {
    const file = String(config.url).split("/").pop()!;
    asked.push(file);
    if (!HAS.includes(file)) throw Object.assign(new Error("404"), { response: { status: 404 } });
    return { data: Buffer.from("image"), status: 200, statusText: "OK", headers: {}, config };
  };
  // The copy Node's own modules load, and the one this file loads.
  for (const client of [axios, createRequire(import.meta.url)("axios")]) (client.default ?? client).defaults.adapter = client.defaults.adapter = adapter;
  const tables = { content_meta: await rows("content_meta") };
  const summary = await prefillCardPosters();
  await wait(400);
  const after = fs.readdirSync(path.join(folder, "w500")).filter((f) => !f.endsWith(".part")).map((f) => `w500/${f}`).sort();
  const prefill = { tables, before: ["w500/fileBBBB2.jpg"], has: HAS, summary, asked, after };

  const out = path.join(here, "jobs.json");
  fs.writeFileSync(out, JSON.stringify({ defs, list, zones, answered, integrity, prefill }) + "\n");
  const size = fs.statSync(out).size;
  if (size > 400_000) throw new Error(`jobs.json is ${size} bytes`);
  console.log(`jobs.json: ${answered} next-due cases in ${ZONES.length} zones, ${integrity.length} integrity runs, prefill "${summary}", ${size} bytes`);
  process.exit(0);
}

main().catch((e) => { console.error(e); process.exit(1); });
