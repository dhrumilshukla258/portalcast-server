// A guide refresh most of whose channels were refused (signing in is paused, the breaker is open) is
// none: the guide keeps its time, so that the next check asks again instead of hours later
// (content/epg.ts).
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
const { fetchAndCacheEpg, mostRefused } = require("../src/content/epg") as typeof import("../src/content/epg");

const HOUR = 3600_000;
const programme = (name: string) => [{ name, start_timestamp: Math.floor(Date.now() / 1000), stop_timestamp: Math.floor(Date.now() / 1000) + 3600 }];
const names = (list: any[]) => (list ?? []).map((p) => p.name);
let refuses: (id: string) => boolean = () => false;

before(async () => {
  await initDB();
  initialConfig.groups = [];
  await writeChannels(["1", "2", "3", "4"].map((id) => ({ id, name: `Channel ${id}`, cmd: "c", tv_genre_id: "1" })));
  (serverManager as any).getProvider = () => ({
    getEPG: async (id: string) => {
      if (refuses(id)) throw new Error("Signing in to the portal failed; the next try is in 30 s at the earliest");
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

test("a guide too old to be read back is not written over", async () => {
  const time = await stored(13 * HOUR);
  refuses = () => true;
  await fetchAndCacheEpg();
  const guide = await readEpgCache();
  assert.equal(new Date(guide.timestamp).getTime(), time);
  assert.deepEqual(names(guide.data["4"]), ["old 4"]);
});

test("a first guide most of which is missing is served, and due again", async () => {
  refuses = (id) => id !== "1";
  await fetchAndCacheEpg();
  const guide = await readEpgCache();
  const age = Date.now() - new Date(guide.timestamp).getTime();
  assert.ok(age > 6 * HOUR && age < 12 * HOUR, `${age / HOUR} h`);
  assert.deepEqual(names(guide.data["1"]), ["new 1"]);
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
