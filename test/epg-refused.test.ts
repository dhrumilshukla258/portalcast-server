// A guide refresh most of whose channels were refused (signing in is paused, the breaker is open) does
// not count as fresh: the next check asks again, after a wait that grows, and what was answered is
// served meanwhile (content/epg.ts).
import { test, before, beforeEach } from "node:test";
import assert from "node:assert/strict";
import fs from "fs";
import os from "os";
import path from "path";

process.env.SQLITE_DB_PATH = fs.mkdtempSync(path.join(os.tmpdir(), "pc-epg-refused-"));
process.env.LOG_LEVEL = "fatal";
process.env.EPG_FETCH_BATCH_DELAY_MS = "0";
const { initDB } = require("../src/db") as typeof import("../src/db");
const { writeChannels, writeEpgCache, readEpgCache } = require("../src/infra/storage") as typeof import("../src/infra/storage");
const { EpgCache } = require("../src/models/EpgCache") as typeof import("../src/models/EpgCache");
const { initialConfig } = require("../src/config/server") as typeof import("../src/config/server");
const { serverManager } = require("../src/serverManager") as typeof import("../src/serverManager");
const { fetchAndCacheEpg, guideMayRefresh, mostRefused } = require("../src/content/epg") as typeof import("../src/content/epg");
const { forgetGuideWaits } = require("../src/content/guideWait") as typeof import("../src/content/guideWait");

const HOUR = 3600_000;
const programme = (name: string) => [{ name, start_timestamp: Math.floor(Date.now() / 1000), stop_timestamp: Math.floor(Date.now() / 1000) + 3600 }];
let shift = 0;
const elapsed = performance.now.bind(performance);
performance.now = () => elapsed() + shift;
const names = (list: any[]) => (list ?? []).map((p) => p.name);
let refuses: (id: string) => boolean = () => false;
let away = false;

before(async () => {
  await initDB();
  initialConfig.groups = [];
  await writeChannels(["1", "2", "3", "4"].map((id) => ({ id, name: `Channel ${id}`, cmd: "c", tv_genre_id: "1" })));
  (serverManager as any).getProvider = () => ({
    getEPG: async (id: string) => {
      if (refuses(id)) throw Object.assign(new Error("refused"), { providerDown: away });
      return { js: programme(`new ${id}`) };
    },
  });
});

beforeEach(() => EpgCache.destroy({ where: {} }));

const stored = async (age: number) => {
  const timestamp = new Date(Date.now() - age);
  await writeEpgCache({ timestamp, data: Object.fromEntries(["1", "2", "3", "4"].map((id) => [id, programme(`old ${id}`)])) });
  return timestamp.getTime();
};

test("most channels refused: the guide keeps its time, and each channel what there is of it", async () => {
  const time = await stored(3 * HOUR);
  refuses = (id) => id !== "1";
  assert.equal((await fetchAndCacheEpg()).timestamp.getTime(), time);
  const guide = await readEpgCache();
  assert.equal(new Date(guide.timestamp).getTime(), time);
  assert.deepEqual(names(guide.data["1"]), ["new 1"]);
  assert.deepEqual(names(guide.data["2"]), ["old 2"]);
});

const ageOf = (guide: any) => (Date.now() - new Date(guide.timestamp).getTime()) / HOUR;

test("not one answer: the stored guide is not touched", async () => {
  const time = await stored(13 * HOUR);
  refuses = () => true;
  await fetchAndCacheEpg();
  const guide = await readEpgCache();
  assert.equal(new Date(guide.timestamp).getTime(), time);
  assert.deepEqual(names(guide.data["4"]), ["old 4"]);
});

test("an old guide, or none: what was answered is served until the next try", async () => {
  refuses = (id) => id !== "1";
  for (const age of [13, 0]) {
    if (age) await stored(age * HOUR);
    else await EpgCache.destroy({ where: {} });
    await fetchAndCacheEpg();
    const guide = await readEpgCache();
    assert.ok(ageOf(guide) > 4.9 && ageOf(guide) < 5.1, `${ageOf(guide)} h`);
    assert.deepEqual(names(guide.data["1"]), ["new 1"]);
  }
});

test("mostly refused each time: ever longer between the tries, three hours at most; a good one ends that", async () => {
  refuses = () => false;
  await fetchAndCacheEpg();
  assert.equal(await guideMayRefresh(), true);
  refuses = () => true;
  for (const hours of [0.5, 1, 2, 3, 3]) {
    await fetchAndCacheEpg();
    shift += (hours - 0.1) * HOUR;
    assert.equal(await guideMayRefresh(), false, `${hours} h`);
    shift += 0.2 * HOUR;
    assert.equal(await guideMayRefresh(), true, `${hours} h`);
  }
  refuses = () => false;
  await fetchAndCacheEpg();
  assert.equal(await guideMayRefresh(), true);
});

test("the provider away: every 30 minutes, however long; an admin's action ends the wait", async () => {
  refuses = () => true;
  away = true;
  for (let i = 0; i < 6; i++) {
    await fetchAndCacheEpg();
    assert.equal(await guideMayRefresh(), false);
    shift += 0.6 * HOUR;
    assert.equal(await guideMayRefresh(), true);
  }
  away = false;
  await fetchAndCacheEpg();
  assert.equal(await guideMayRefresh(), false);
  forgetGuideWaits();
  assert.equal(await guideMayRefresh(), true);
});

test("a few refused: a refresh like any other", async () => {
  const time = await stored(3 * HOUR);
  refuses = (id) => id === "2";
  await fetchAndCacheEpg();
  const guide = await readEpgCache();
  assert.ok(new Date(guide.timestamp).getTime() > time);
  assert.deepEqual([names(guide.data["1"]), names(guide.data["2"])], [["new 1"], ["old 2"]]);
});

test("what counts as most", () => {
  assert.deepEqual([[0, 0], [1, 2], [2, 3], [5, 5]].map(([refused, asked]) => mostRefused(refused, asked)), [false, false, true, true]);
});
