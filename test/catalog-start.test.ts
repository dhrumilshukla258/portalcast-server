// The catalog file found at the start: one older than the database is served and built again by the
// poll, 10 minutes after the load at the earliest; one of another profile is built again at once.
// The poll and its clock are the test's. The tests share one server state and run in order.
import { test, after } from "node:test";
import assert from "node:assert/strict";
import path from "path";
import { initDB, sequelize } from "../src/db";
import { dataDir, databasePath } from "../src/infra/paths";
import { loadSettings, saveSetting } from "../src/config/settings";
import { setChangeCapture } from "../src/content/catalog/changes";
import { buildSnapshotInProcess } from "../src/content/catalog/buildProcess";
import { COPY_COLUMNS, keptCatalog, setChildBuildForTest, setHoldAllowedForTest, startCatalogSnapshot } from "../src/content/catalog/store";

const sleep = (ms: number) => new Promise((r) => setTimeout(r, ms));
const realNow = Date.now, realInterval = globalThis.setInterval;
let now = realNow();
let poll: (() => void) | null = null;
let builds = 0;
after(() => { Date.now = realNow; globalThis.setInterval = realInterval; });

const title = (n: number) => sequelize.query(`INSERT INTO content_meta (id, type, name, createdAt, updatedAt) VALUES ('movie_${n}', 'movie', 'Invented ${n}', '', '')`);
const profileAt = (ms: number) => sequelize.query(`UPDATE config_profiles SET updatedAt = '${new Date(ms).toISOString().replace("T", " ").replace("Z", " +00:00")}'`);
/** Polls every 5 s for this long. */
async function pass(seconds: number) {
  for (let t = 0; t < seconds; t += 5) { now += 5000; poll!(); await sleep(5); }
}
const built = async (n: number) => { for (let i = 0; i < 1000 && builds < n; i++) await sleep(10); };

test("a stale file is served, and built again 10 minutes after the load", async () => {
  await initDB();
  await loadSettings();
  setHoldAllowedForTest(true); // no front door in a test
  await saveSetting("catalogSnapshot", true);
  await saveSetting("catalogHold", "onDemand");
  await saveSetting("catalogBuild", "process");
  await sequelize.query("DELETE FROM config_profiles");
  await sequelize.query("INSERT INTO config_profiles (id, name, config, isActive, isEnabled, createdAt, updatedAt) VALUES (1, 'One', '{}', 1, 1, '', '')");
  await profileAt(now - 3_600_000);
  await setChangeCapture(sequelize, true);
  await title(1);
  const old = await buildSnapshotInProcess({ dbPath: databasePath, copyColumns: COPY_COLUMNS, genres: { movie: [], series: [] } }, path.join(dataDir, "catalog"));
  await title(2);

  Date.now = () => now;
  (globalThis as any).setInterval = (fn: any, ms: number, ...rest: any[]) => {
    if (ms === 5000 && /\bpoll\(\)/.test(String(fn))) { poll = fn; return { unref() {} }; }
    return realInterval(fn, ms, ...rest);
  };
  setChildBuildForTest((input, dir, opts) => { builds++; return buildSnapshotInProcess(input, dir, opts); });
  await startCatalogSnapshot();
  await sleep(100);
  assert.equal(builds, 0, "no build at the start");
  assert.equal(keptCatalog()!.version, old.version, "the old file is served");
  await pass(595);
  assert.equal(builds, 0, "not before 10 minutes");
  await pass(10);
  await built(1);
  assert.equal(builds, 1, "and not later");
  for (let i = 0; i < 1000 && keptCatalog()!.version === old.version; i++) await sleep(10);
  assert.ok(keptCatalog()!.version > old.version);
});

test("a file of another profile is built again at once, though the change log has not moved", async () => {
  await sleep(200); // the build above has ended
  const before = keptCatalog()!;
  await profileAt(Date.parse(before.builtAt) + 1000);
  await startCatalogSnapshot();
  await built(2);
  assert.equal(builds, 2);
  for (let i = 0; i < 1000 && keptCatalog()!.builtAt === before.builtAt; i++) await sleep(10);
  assert.notEqual(keptCatalog()!.builtAt, before.builtAt);
});
