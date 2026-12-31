// A provider that answers with nothing has not lost a series: its stored episodes stay, and its category too
// (services/xtreamCache.ts fetchSeriesInfo, cleanupGenres).
import { test, before } from "node:test";
import assert from "node:assert/strict";
import fs from "fs";
import os from "os";
import path from "path";

process.env.SQLITE_DB_PATH = fs.mkdtempSync(path.join(os.tmpdir(), "pc-series-info-"));
process.env.LOG_LEVEL = "fatal";
const { initDB } = require("../src/db") as typeof import("../src/db");
const { serverManager } = require("../src/serverManager") as typeof import("../src/serverManager");
const { readGenres, upsertGenre } = require("../src/infra/storage") as typeof import("../src/infra/storage");
const { cleanupGenres, fetchSeriesInfo, invalidateSeriesSourceCache, warmVodCache, xtreamCache } = require("../src/services/xtreamCache") as typeof import("../src/services/xtreamCache");

const { seriesFlag } = require("../src/config/server") as typeof import("../src/config/server");

const season = { id: "71", is_season: 1, season_number: 1 };
const episode = { id: "711", is_episode: 1, name: "One", series_number: 1 };
let seasons: object[] = [], episodes: object[] = [];
const answer = async ({ seasonId, page }: any) => ({ js: { data: page > 1 ? [] : seasonId ? episodes : seasons } });
const stored = async () => Object.values((await xtreamCache.get<any>("series_info_7"))?.episodes ?? {}).flat().length;

before(async () => {
  await initDB();
  (serverManager as any).getProvider = () => ({ getMovies: answer, getSeries: answer });
  await upsertGenre({ id: "10", title: "Shows" }, "series");
  await xtreamCache.set("series_list_10", [{ series_id: 7, name: "A show" }]);
});

test("an empty answer is no series without episodes: its category stays", async () => {
  await fetchSeriesInfo(7);
  assert.equal(await xtreamCache.get("series_info_7"), undefined);
  await cleanupGenres();
  assert.deepEqual((await readGenres("series")).map((g) => g.id), ["10"]);
});

test("episodes that are stored outlive an answer without any", async () => {
  [seasons, episodes] = [[season], [episode]];
  await fetchSeriesInfo(7);
  assert.equal(await stored(), 1);
  for (seasons of [[], [season]]) {
    episodes = [];
    await fetchSeriesInfo(7);
    assert.equal(await stored(), 1);
  }
});

test("where series are kept apart, a film category says nothing of the series category with its number", async () => {
  await upsertGenre({ id: "20", title: "More shows" }, "series");
  await xtreamCache.set("portal_series_source", "native");
  invalidateSeriesSourceCache();
  await xtreamCache.set("vod_streams_20", [{ stream_id: 5, name: "A film" }]);
  await cleanupGenres();
  assert.ok((await readGenres("series")).some((g) => g.id === "20"));
});

test("where series are kept apart, a flagged item among the films leaves the series list whole and ends the reading", async () => {
  await xtreamCache.set("portal_series_source", "native");
  invalidateSeriesSourceCache();
  await upsertGenre({ id: "30", title: "Films" }, "movie");
  await xtreamCache.set("series_list_30", [{ series_id: 1, name: "One" }, { series_id: 2, name: "Two" }]);
  const asked: number[] = [];
  (serverManager as any).getProvider = () => ({
    getMovies: async ({ category, page }: any) => {
      if (category === "30") asked.push(page);
      return { js: { data: page === 1 ? [{ id: "9", name: "Stray", [seriesFlag()]: 1 }] : [] } };
    },
  });
  await warmVodCache();
  assert.equal((await xtreamCache.get<any[]>("series_list_30"))?.length, 2);
  assert.deepEqual(asked, [1]);
});
