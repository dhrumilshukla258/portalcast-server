// Much of a list goes only when it was missing twice (services/listDoubts.ts), as in the front door
// (rust/crates/lists/src/list_catchup.rs), which reads and writes the same record.
import { test, before, beforeEach, after } from "node:test";
import assert from "node:assert/strict";
import fs from "fs";
import os from "os";
import path from "path";

process.env.SQLITE_DB_PATH = fs.mkdtempSync(path.join(os.tmpdir(), "pc-list-doubts-"));
process.env.LOG_LEVEL = "silent";
const { initDB } = require("../src/db") as typeof import("../src/db");
const { catchupScan, clearXtreamMem, xtreamCache } = require("../src/services/xtreamCache") as typeof import("../src/services/xtreamCache");
const { doubtedLists } = require("../src/services/listDoubts") as typeof import("../src/services/listDoubts");
const { sweepStaleContent } = require("../src/content/metaEnrichment") as typeof import("../src/content/metaEnrichment");
const { upsertGenre } = require("../src/infra/storage") as typeof import("../src/infra/storage");
const { serverManager } = require("../src/serverManager") as typeof import("../src/serverManager");
const { Genre } = require("../src/models/Genre") as typeof import("../src/models/Genre");
const { SystemConfig } = require("../src/models/SystemConfig") as typeof import("../src/models/SystemConfig");
const { XtreamCache } = require("../src/models/XtreamCache") as typeof import("../src/models/XtreamCache");

const KEY = "content_sweep_doubts";
const HOUR = 3600_000;
const now = Date.now;
let ahead = 0;
let shelf: number[] = [], total: number | null = null, fails = false;
const asked: string[] = [];
const range = (from: number, to: number) => Array.from({ length: to - from + 1 }, (_, i) => from + i);
const list = (ids: number[]) => xtreamCache.set("vod_streams_10", ids.map((id, i) => ({ num: i + 1, stream_id: id })));
const left = async () => ((await xtreamCache.get<any[]>("vod_streams_10")) ?? []).map((m) => m.stream_id);

before(async () => {
  await initDB();
  Date.now = () => now() + ahead;
  (serverManager as any).getProvider = () => ({
    getMovies: async ({ category, page }: any) => {
      asked.push(String(category));
      if (fails) throw new Error("away");
      return { js: { total_items: total ?? shelf.length, data: page === 1 && category === "10" ? shelf.map((id) => ({ id: String(id), name: `Film ${id}` })) : [] } };
    },
  });
});
beforeEach(async () => {
  await XtreamCache.destroy({ where: {} });
  await Genre.destroy({ where: {} });
  await SystemConfig.destroy({ where: { key: KEY } });
  clearXtreamMem();
  await upsertGenre({ id: "10", title: "Films", profileId: 1 }, "movie");
  [ahead, total, fails] = [0, null, false];
  asked.length = 0;
});
after(() => { Date.now = now; });

/** The provider has these, so many hours later; gives what is hidden. */
async function look(hours: number, ids: number[]): Promise<string[]> {
  ahead += hours * HOUR;
  shelf = ids;
  const gone: string[] = [];
  await catchupScan({ onRemoved: (id) => { gone.push(id); } });
  return gone;
}

test("more than half of a small list, and many of a long one, go at the second look", async () => {
  await list(range(1, 20));
  assert.deepEqual(await look(0, [1]), []);
  assert.deepEqual(await look(1, [1]), [], "not within a day");
  assert.equal((await left()).length, 20);
  assert.equal((await look(23, [1])).length, 19);
  assert.deepEqual(await left(), [1]);
  assert.deepEqual(await doubtedLists(), []);

  await list(range(1, 20));
  assert.equal((await look(0, range(1, 10))).length, 10, "half of it goes at once");
  await list(range(1, 4000));
  assert.deepEqual(await look(0, range(1, 3799)), []);
  assert.equal((await left()).length, 4000);
});

test("only what was missing both times goes; what is new comes all the same", async () => {
  await list(range(1, 200));
  assert.deepEqual(await look(0, range(1, 100)), []);
  assert.deepEqual(await look(24, range(101, 200)), []);
  assert.equal((await look(24, range(61, 160))).length, 60);
  assert.deepEqual(await left(), range(61, 200));
  assert.deepEqual(await look(1, [...range(61, 100), 300]), []);
  assert.deepEqual((await left())[0], 300);
});

test("a look that finds all, proves nothing or gets no answer ends the doubt", async () => {
  await list(range(1, 200));
  for (const between of [() => { shelf = range(1, 200); }, () => { shelf = []; }, () => { total = 150; }, () => { fails = true; }]) {
    assert.deepEqual(await look(0, range(1, 10)), []);
    assert.deepEqual(await doubtedLists(), ["vod_streams_10"]);
    between();
    await look(0, shelf);
    [total, fails] = [null, false];
    assert.deepEqual(await doubtedLists(), [], String(between));
    assert.deepEqual(await look(24, range(1, 10)), []);
    await SystemConfig.destroy({ where: { key: KEY } });
  }
  assert.equal((await left()).length, 200);
});

test("the front door's doubts go on here, and are looked at again the next day", async () => {
  await list([501, 504, 505]);
  for (const n of range(20, 29)) await upsertGenre({ id: String(n), title: `Group ${n}`, profileId: 1 }, "movie");
  // As rust/crates/lists/src/list_catchup.rs writes it: 501 and 504.
  await SystemConfig.upsert({ key: KEY, value: { vod_streams_10: { at: Date.now() - 21 * HOUR, films: [501, 3], shows: [] } } } as any);
  await SystemConfig.upsert({ key: "content_sweep_cursor", value: 3 } as any);
  shelf = [505];
  await sweepStaleContent();
  assert.ok(asked.includes("10"), "beside the five whose turn it is");
  assert.equal(new Set(asked).size, 6);
  assert.deepEqual(await left(), [505]);
  assert.deepEqual(await doubtedLists(), []);
  // And as it is written here.
  await list([501, 504, 505]);
  await look(0, [505]);
  const row: any = (await SystemConfig.findByPk(KEY))!.value;
  assert.deepEqual([row.vod_streams_10.films, row.vod_streams_10.shows], [[501, 3], []]);
});
