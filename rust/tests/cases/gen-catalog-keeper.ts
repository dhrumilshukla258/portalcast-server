// Writes rust/tests/cases/catalog-keeper.json: what Node's catalog keeper does (src/content/catalog/store.ts,
// changes.ts, src/infra/answerVersion.ts), on small databases with invented titles and a clock of its own.
// rust/crates/upkeep/src/catalog_keeper.rs, catalog_triggers.rs and answer_version.rs replay it.
//   triggers, logTable   the texts in the database after setChangeCapture
//   copyColumns          store.ts COPY_COLUMNS
//   writes               one write after another: the change log and the version's parts after each poll.
//                        `note`: what the writer tells beside the write; `moved`: the version did
//   timeline             polls every 5 s over an hour; every build with its time, reason and outcome
//   starts               what is made of the files found at the start; `profileAt`: when the active profile changed
// Each part runs in a process of its own: the keeper's state is one per process.
// Run: node scripts/in-temp.mjs rust/tests/cases/gen-catalog-keeper.ts
import { spawnSync } from "child_process";
import crypto from "crypto";
import fs from "fs";
import os from "os";
import path from "path";
import { fileURLToPath } from "url";

const self = fileURLToPath(import.meta.url);
const part = process.env.KEEPER_PART;
const START_CASES = ["current", "stale", "other profile", "changed during the build", "cut", "no magic", "old format", "newer", "newer and current", "none"];
const AT = "2026-12-22 10:00:00.000 +00:00";
/** When the files of the starts were finished. */
const BUILT_AT = "2026-12-22T12:00:00.000Z";
const PROFILE_AT: Record<string, string> = { "other profile": "2026-12-22 13:00:00.000 +00:00", "changed during the build": "2026-12-22 11:59:30.000 +00:00" };

function run(name: string): any {
  const dir = fs.mkdtempSync(path.join(os.tmpdir(), "pc-gen-catalog-keeper-"));
  const out = path.join(dir, "out.json");
  const env = { ...process.env, KEEPER_PART: name, KEEPER_OUT: out, SQLITE_DB_PATH: dir, JWT_SECRET: crypto.randomBytes(32).toString("hex") };
  const done = spawnSync(process.execPath, [...process.execArgv, self], { env, stdio: ["ignore", "ignore", "inherit"] });
  if (done.status !== 0) throw new Error(`${name}: exit ${done.status}`);
  const said = JSON.parse(fs.readFileSync(out, "utf8"));
  try { fs.rmSync(dir, { recursive: true, force: true }); } catch { /* still open on Windows */ }
  return said;
}

const sleep = (ms: number) => new Promise((r) => setTimeout(r, ms));

/** The keeper's 5 s poll, kept from the timer. */
let poll: (() => void) | null = null;
/** Every build's reason, from the keeper's own log lines. */
const reasons: string[] = [];

async function setUp() {
  const real = globalThis.setInterval;
  (globalThis as any).setInterval = (fn: any, ms: number, ...rest: any[]) => {
    if (ms === 5000 && /\bpoll\(\)/.test(String(fn))) { poll = fn; return { unref() {} }; }
    return real(fn, ms, ...rest);
  };
  const { initDB, sequelize } = await import("../../../src/db");
  await initDB();
  const { logger } = await import("../../../src/infra/logger");
  for (const level of ["info", "warn"] as const) {
    const was = (logger as any)[level].bind(logger);
    (logger as any)[level] = (line: any, ...rest: any[]) => {
      const m = /^\[catalog\] (?:snapshot v\d+|(?:child|snapshot) build failed) \(([^,)]+)/.exec(String(line));
      if (m) reasons.push(m[1]);
      return was(line, ...rest);
    };
  }
  const settings = await import("../../../src/config/settings");
  await settings.loadSettings();
  await settings.saveSetting("catalogSnapshot", true);
  await settings.saveSetting("catalogHold", "onDemand");
  await settings.saveSetting("catalogBuild", "process");
  const store = await import("../../../src/content/catalog/store");
  store.setHoldAllowedForTest(true);
  const sql = async (text: string) => { await sequelize.query(text); };
  await sql(`INSERT INTO config_profiles (id, name, config, isActive, isEnabled, createdAt, updatedAt) VALUES (1, 'One', '{}', 1, 1, '${AT}', '${AT}')`);
  await sql(`INSERT INTO config_profiles (id, name, config, isActive, isEnabled, createdAt, updatedAt) VALUES (2, 'Two', '{}', 0, 1, '${AT}', '${AT}')`);
  await sql(`INSERT INTO genres (id, title, number, type, profileId, createdAt, updatedAt) VALUES ('1_movie_10', 'Plays', 1, 'movie', 1, '${AT}', '${AT}')`);
  return { sequelize, store, sql, saveSetting: settings.saveSetting };
}

const newest = async (sequelize: any) => Number(((await sequelize.query("SELECT IFNULL(MAX(seq), 0) AS v FROM catalog_changes"))[0] as any[])[0].v);
const movie = (n: number) => `INSERT INTO content_meta (id, type, name, createdAt, updatedAt) VALUES ('movie_${n}', 'movie', 'Invented ${n}', '${AT}', '${AT}')`;

// ── one write after another ──

interface Write { name: string; sql: string[]; note?: string; node?: () => Promise<unknown> }

async function writes() {
  const { sequelize, store, sql, saveSetting } = await setUp();
  const { onDiscoverCacheClear, clearDiscoverCache } = await import("../../../src/services/discoverCache");
  const { onMediaInfoChange, recordMediaInfo } = await import("../../../src/content/mediaInfo");
  const { onSettingChange } = await import("../../../src/config/settings");
  const { bumpAnswerInputs, catalogAnswerVersion } = await import("../../../src/infra/answerVersion");
  const { ContentOverride } = await import("../../../src/models/ContentOverride");
  const { GenreOverride } = await import("../../../src/models/GenreOverride");
  const { ConfigProfile } = await import("../../../src/models/ConfigProfile");
  // As src/server.ts ties them.
  onDiscoverCacheClear(bumpAnswerInputs);
  onMediaInfoChange(bumpAnswerInputs);
  onSettingChange(bumpAnswerInputs);
  await store.startCatalogSnapshot();
  const rows = async (text: string) => (await sequelize.query(text))[0] as any[];
  const triggers = await rows("SELECT name, sql FROM sqlite_master WHERE type = 'trigger' ORDER BY name");
  const [table] = await rows("SELECT sql FROM sqlite_master WHERE name = 'catalog_changes'");

  const list = (key: string, value: string, expires: string) =>
    `INSERT INTO xtream_cache (key, value, expiresAt) VALUES ('${key}', '${value}', '${expires}') ON CONFLICT (key) DO UPDATE SET value = excluded.value, expiresAt = excluded.expiresAt`;
  const active = async (id: number) => {
    await ConfigProfile.update({ isActive: false }, { where: {} });
    await ConfigProfile.update({ isActive: true }, { where: { id } });
  };
  const activeSql = (id: number) => ["UPDATE config_profiles SET isActive = 0", `UPDATE config_profiles SET isActive = 1 WHERE id = ${id}`];
  const steps: Write[] = [
    { name: "a new title", sql: [movie(1)] },
    { name: "the title's bookkeeping", sql: ["UPDATE content_meta SET updatedAt = 'x', detailsCheckedAt = 'x', omdbCheckedAt = 'x', ratingsCheckedAt = 'x', backdropCheckedAt = 'x' WHERE id = 'movie_1'"] },
    { name: "the same name again", sql: ["UPDATE content_meta SET name = 'Invented 1' WHERE id = 'movie_1'"] },
    { name: "another name", sql: ["UPDATE content_meta SET name = 'Invented one' WHERE id = 'movie_1'"] },
    { name: "a value cleared", sql: ["UPDATE content_meta SET name = NULL WHERE id = 'movie_1'"] },
    { name: "a title replaced", sql: [movie(1).replace("INSERT", "INSERT OR REPLACE")] },
    { name: "a title upserted", sql: [`${movie(1)} ON CONFLICT (id) DO UPDATE SET overview = 'A plot'`] },
    { name: "a genre", sql: ["INSERT INTO content_genres (contentId, value) VALUES ('movie_1', 'Drama')"] },
    { name: "a country and a theme", sql: ["INSERT INTO content_countries (contentId, value) VALUES ('movie_1', 'Nowhere')", "INSERT OR IGNORE INTO content_themes (contentId, value) VALUES ('movie_1', 'Sea')"] },
    { name: "a person", sql: ["INSERT INTO people (id, name) VALUES (1, 'Ann Invented')"] },
    { name: "a person looked at", sql: ["UPDATE people SET detailsCheckedAt = '2026' WHERE id = 1"] },
    { name: "a person's number", sql: ["UPDATE people SET id = 2 WHERE id = 1"] },
    { name: "a credit", sql: ["INSERT INTO title_people (titleKey, personId, kind, sortOrder) VALUES ('movie:1', 2, 'cast', 0)"] },
    { name: "a credit gone", sql: ["DELETE FROM title_people WHERE personId = 2"] },
    { name: "a movie list", sql: [list("vod_streams_10", "[1]", "2026")] },
    { name: "the list kept longer", sql: [list("vod_streams_10", "[1]", "2027")] },
    { name: "the list changed", sql: [list("vod_streams_10", "[1,2]", "2027")] },
    { name: "a series list", sql: [list("series_list_4", "[]", "2027")] },
    { name: "another cached answer", sql: [list("series_info_4", "{}", "2027")] },
    { name: "a list gone", sql: ["DELETE FROM xtream_cache WHERE key = 'series_list_4'"] },
    { name: "a category", sql: [`INSERT INTO genres (id, title, number, type, profileId, createdAt, updatedAt) VALUES ('1_movie_11', 'Songs', 2, 'movie', 1, '${AT}', '${AT}')`] },
    { name: "the category written again", sql: ["UPDATE genres SET title = 'Songs', updatedAt = 'x' WHERE id = '1_movie_11'"] },
    { name: "the categories stored anew", sql: ["BEGIN", "DELETE FROM genres WHERE profileId = 1", `INSERT INTO genres (id, title, number, type, profileId, createdAt, updatedAt) VALUES ('1_movie_10', 'Plays', 1, 'movie', 1, '${AT}', '${AT}')`, "COMMIT"] },
    { name: "a title hidden", note: "override", sql: [`INSERT INTO content_overrides (item_key, item_type, hidden, createdAt, updatedAt) VALUES ('movie_1', 'movie', 1, '${AT}', '${AT}')`], node: () => ContentOverride.create({ item_key: "movie_1", item_type: "movie", hidden: true } as any) },
    { name: "and shown", note: "override", sql: ["DELETE FROM content_overrides WHERE item_key = 'movie_1'"], node: () => ContentOverride.destroy({ where: { item_key: "movie_1" } }) },
    { name: "a category hidden", note: "override", sql: [`INSERT INTO genre_overrides (genre_key, hidden, createdAt, updatedAt) VALUES ('p1:movie_10', 1, '${AT}', '${AT}')`], node: () => GenreOverride.create({ genre_key: "p1:movie_10", hidden: true } as any) },
    { name: "a setting saved", note: "setting", sql: [`INSERT INTO system_config (key, value, createdAt, updatedAt) VALUES ('setting:chartCountry', '{"v":"GB"}', '${AT}', '${AT}')`], node: () => saveSetting("chartCountry", "GB") },
    { name: "a picture size", note: "media_info", sql: [], node: () => recordMediaInfo(1, { itemType: "movie", itemId: "1", width: 1920, height: 1080 }) },
    { name: "the same picture size", sql: [], node: () => recordMediaInfo(1, { itemType: "movie", itemId: "1", width: 1920, height: 1080 }) },
    { name: "a library scanned", note: "titles_cleared", sql: [], node: async () => clearDiscoverCache() },
    { name: "the other profile", note: "profile_2", sql: activeSql(2), node: () => active(2) },
    { name: "and back", note: "profile_1", sql: activeSql(1), node: () => active(1) },
    { name: "a title gone, with its tags", sql: ["DELETE FROM content_meta WHERE id = 'movie_1'"] },
    { name: "nothing", sql: [] },
  ];

  const now = async () => {
    poll!();
    await sleep(40);
    const version = await catalogAnswerVersion();
    if (!version) throw new Error("no version");
    return version;
  };
  let before = await now();
  const first = before.split(".");
  const out = [];
  for (const step of steps) {
    if (step.node) await step.node();
    else for (const text of step.sql) await sql(text);
    const version = await now();
    const [, seq, , , profile] = version.split(".");
    const log = (await rows("SELECT seq, tbl, key FROM catalog_changes ORDER BY seq")).map((r) => [r.seq, r.tbl, r.key]);
    out.push({ name: step.name, sql: step.sql, note: step.note ?? null, seq: Number(seq), profile: Number(profile), moved: version !== before, log });
    before = version;
  }
  return { triggers, logTable: table.sql, copyColumns: store.COPY_COLUMNS, writes: { seq: Number(first[1]), profile: Number(first[4]), steps: out } };
}

// ── an hour of polls ──

async function timeline() {
  const STEP = 5;
  /** Seconds. A build takes `takes`; one that is not `ok` fails at its end. */
  const events: { at: number; write?: number; profile?: true; reader?: boolean }[] = [
    { at: 30, write: 1 }, // waits a minute, and for 10 minutes since the last build
    { at: 60, write: 2 }, // the minute counts from the first change
    { at: 620, write: 3 }, // during a build
    { at: 2000, write: 4 },
    { at: 2070, profile: true }, // during a build: right after it
    { at: 2500, profile: true },
    { at: 2700, reader: false }, // built again, once
    { at: 2800, reader: false },
    { at: 2900, reader: true },
    { at: 2950, reader: false },
    { at: 3000, write: 5 },
  ];
  const takes = [10, 20, 10, 30, 10, 10, 10, 10, 10, 10];
  const fails = new Set([8, 9]);
  const LAST = 3695;

  const { sequelize, store, sql } = await setUp();
  const { buildSnapshotInProcess } = await import("../../../src/content/catalog/buildProcess");
  // Now, or the clean-up of the log (30 days) would take every entry.
  const zero = Date.now();
  let now = zero;
  Date.now = () => now;
  const builds: { at: number; ends: number; ok: boolean; why?: string; version?: number }[] = [];
  let release: (() => void) | null = null;
  store.setChildBuildForTest(async (input, dir, opts) => {
    const n = builds.length;
    if (n >= takes.length) throw new Error("more builds than expected");
    const at = (now - zero) / 1000;
    builds.push({ at, ends: at + takes[n], ok: !fails.has(n) });
    // Built at once, told at its end: a write in between is not in the file.
    const built = fails.has(n) ? null : await buildSnapshotInProcess(input, dir, opts);
    await new Promise<void>((r) => { release = r; });
    if (!built) throw new Error("made to fail");
    return built;
  });
  const started = store.startCatalogSnapshot();
  let told = 0;
  /** A build that began has read the database. */
  const settled = async () => { for (let i = 0; i < 1000 && told < builds.length && !release; i++) await sleep(10); };
  for (let i = 0; i < 400 && !builds.length; i++) await sleep(10);
  await settled();
  const log: [number, number][] = [];
  for (let t = 0; t <= LAST; t += STEP) {
    now = zero + t * 1000;
    for (const e of events.filter((e) => e.at === t)) {
      if (e.write) await sql(movie(e.write));
      if (e.profile) store.rebuildCatalogSoon("profile switch");
      if (e.reader !== undefined) {
        const kept = store.keptCatalog()!, st = fs.statSync(kept.file);
        void store.checkHeldByFront(async () => ({ file: path.basename(kept.file), bytes: st.size, modifiedMs: Math.floor(st.mtimeMs), ok: e.reader! }));
        await sleep(40);
      }
    }
    const seq = await newest(sequelize);
    if (!log.length || log[log.length - 1][1] !== seq) log.push([t, seq]);
    const running = builds[builds.length - 1];
    await settled(); // one asked for above
    if (release && running.ends === t) {
      const said = reasons.length;
      told++;
      const end = release as () => void;
      release = null;
      end();
      for (let i = 0; i < 1000 && reasons.length === said; i++) await sleep(10);
      await sleep(80);
      running.why = reasons[said];
      if (running.ok) running.version = store.keptCatalogVersion()!;
      if (builds.length === 1) await started;
    }
    poll?.();
    await sleep(25);
    await settled();
  }
  // Two builds of a child failed: from here on Node builds in a worker, which Rust does not have.
  return { step: STEP, last: LAST, events: events.filter((e) => !e.write), log, builds };
}

// ── the files at the start ──

async function start(name: string) {
  const { sequelize, store, sql } = await setUp();
  const { buildSnapshotInProcess } = await import("../../../src/content/catalog/buildProcess");
  const { setChangeCapture } = await import("../../../src/content/catalog/changes");
  const { databasePath, dataDir } = await import("../../../src/infra/paths");
  await setChangeCapture(sequelize, true);
  await sql(movie(1));
  const dir = path.join(dataDir, "catalog");
  const built = await buildSnapshotInProcess({ dbPath: databasePath, copyColumns: store.COPY_COLUMNS, genres: { movie: ["10"], series: [] } }, dir, { builtAt: BUILT_AT });
  const good = fs.readFileSync(built.file);
  const changed = (from: string, to: string) => Buffer.from(good.toString("latin1").replace(from, to), "latin1");
  const files: Record<string, Buffer> = {};
  const own = path.basename(built.file);
  if (["current", "stale"].includes(name) || PROFILE_AT[name]) files[own] = good;
  if (name === "cut") files[own] = good.subarray(0, good.length - 200);
  if (name === "no magic") files[own] = changed("PCCAT01", "PCCAT00");
  if (name === "old format") files[own] = changed('"format":2', '"format":1');
  if (name.startsWith("newer")) files["snapshot-999.bin"] = good;
  if (name === "newer and current") files[own] = good;
  fs.rmSync(built.file);
  for (const [file, bytes] of Object.entries(files)) fs.writeFileSync(path.join(dir, file), bytes);
  if (name === "stale") await sql(movie(2));
  const profileAt = PROFILE_AT[name] ?? AT;
  await sql(`UPDATE config_profiles SET updatedAt = '${profileAt}' WHERE isActive = 1`);
  const seq = await newest(sequelize);
  const kept: (number | null)[] = [];
  store.setChildBuildForTest(async (input, to, opts) => { kept.push(store.keptCatalogVersion()); return buildSnapshotInProcess(input, to, opts); });
  await store.startCatalogSnapshot();
  await sleep(300);
  for (let i = 0; i < 500 && reasons.length < kept.length; i++) await sleep(10);
  return {
    name, newest: seq, profileAt, build: reasons[0] ?? null, builds: reasons.length,
    // Before a build that was due: the file served meanwhile.
    kept: kept.length ? kept[0] : store.keptCatalogVersion(),
    files: Object.fromEntries(Object.entries(files).map(([file, bytes]) => [file, bytes.toString("base64")])),
  };
}

async function main() {
  if (part) {
    const said = part === "writes" ? await writes() : part === "timeline" ? await timeline() : await start(part);
    fs.writeFileSync(process.env.KEEPER_OUT!, JSON.stringify(said));
    process.exit(0);
  }
  const data = { ...run("writes"), timeline: run("timeline"), starts: START_CASES.map(run) };
  const file = path.join(path.dirname(self), "catalog-keeper.json");
  fs.writeFileSync(file, `${JSON.stringify(data, null, 1)}\n`);
  console.log(`${data.writes.steps.length} writes, ${data.timeline.builds.length} builds, ${data.starts.length} starts; ${Math.round(fs.statSync(file).size / 1024)} KB`);
}
main().catch((e) => { console.error(e); process.exit(1); });
