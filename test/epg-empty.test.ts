// A guide refresh whose every answer is empty costs no guide and leaves no channel out later (content/epg.ts), and a
// stored guide is served as long as it has programmes that have not ended (content/epgServe.ts).
import { test, before, beforeEach } from "node:test";
import assert from "node:assert/strict";
import fs from "fs";
import os from "os";
import path from "path";

process.env.SQLITE_DB_PATH = fs.mkdtempSync(path.join(os.tmpdir(), "pc-epg-empty-"));
process.env.LOG_LEVEL = "fatal";
process.env.EPG_FETCH_BATCH_DELAY_MS = "0";
const { initDB } = require("../src/db") as typeof import("../src/db");
const { writeChannels, writeEpgCache, readEpgCache } = require("../src/infra/storage") as typeof import("../src/infra/storage");
const { EpgCache } = require("../src/models/EpgCache") as typeof import("../src/models/EpgCache");
const { initialConfig } = require("../src/config/server") as typeof import("../src/config/server");
const { serverManager } = require("../src/serverManager") as typeof import("../src/serverManager");
const { fetchAndCacheEpg, guideMayRefresh } = require("../src/content/epg") as typeof import("../src/content/epg");
const { epgGuideStamp, getEpgSnapshot } = require("../src/content/epgServe") as typeof import("../src/content/epgServe");
const { forgetGuideWaits } = require("../src/content/guideWait") as typeof import("../src/content/guideWait");

const HOUR = 3600_000;
let shift = 0;
const elapsed = performance.now.bind(performance);
performance.now = () => elapsed() + shift;
let asked: string[] = [];
let answer: (id: string) => object[] = () => [];
/** From an hour ago, for so many hours. */
const programme = (name: string, hours: number) => [{ name, start_timestamp: Math.floor(Date.now() / 1000) - 3600, stop_timestamp: Math.floor(Date.now() / 1000) - 3600 + hours * 3600 }];
const stored = async (age: number, hours: number) => {
  const timestamp = new Date(Date.now() - age);
  await writeEpgCache({ timestamp, data: { "1": programme("old", hours), "2": [] } });
  return timestamp.getTime();
};

before(async () => {
  await initDB();
  initialConfig.groups = [];
  await writeChannels(["1", "2"].map((id) => ({ id, name: `Channel ${id}`, cmd: "c", tv_genre_id: "1" })));
  (serverManager as any).getProvider = () => ({ getEPG: async (id: string) => { asked.push(id); return { js: answer(id) }; } });
});
beforeEach(async () => { await EpgCache.destroy({ where: {} }); forgetGuideWaits(); asked = []; answer = () => []; });

test("nothing but empty answers, three times: the guide keeps its programmes and its time, all are asked again after 6 h", async () => {
  const time = await stored(7 * HOUR, 48);
  for (let round = 1; round <= 3; round++) {
    assert.equal((await fetchAndCacheEpg()).timestamp.getTime(), time);
    const guide = await readEpgCache();
    assert.equal(new Date(guide.timestamp).getTime(), time);
    assert.equal(guide.data["1"][0].name, "old");
    assert.equal(asked.length, 2 * round);
    shift += 5.9 * HOUR;
    assert.equal(await guideMayRefresh(), false);
    shift += 0.2 * HOUR;
    assert.equal(await guideMayRefresh(), true);
  }
  answer = (id) => (id === "1" ? programme("new", 2) : []);
  await fetchAndCacheEpg();
  assert.equal((await readEpgCache()).data["1"][0].name, "new");
});

test("a guide that has ended is not held on to", async () => {
  await stored(7 * HOUR, 0.5);
  await fetchAndCacheEpg();
  assert.deepEqual((await readEpgCache()).data, { "1": [], "2": [] });
});

test("older than 12 h: due, but served until its last programme has ended", async (t) => {
  const time = await stored(13 * HOUR, 3);
  assert.equal(await epgGuideStamp(), null);
  assert.equal((await getEpgSnapshot())?.timestamp.getTime(), time);
  const now = Date.now();
  let at = now + 3 * HOUR;
  t.mock.method(Date, "now", () => at);
  assert.equal(await getEpgSnapshot(), null);
  assert.equal(await getEpgSnapshot(), null);
  at = now; // the clock was ahead
  assert.ok(await getEpgSnapshot());
});
