// The provider's lists when the Rust front door keeps them (content/listsFromRust.ts, infra/listCalls.ts):
// nothing here writes them, what is wanted is asked for, and copies in memory go when it says what it wrote.
import { test, before, beforeEach, after } from "node:test";
import assert from "node:assert/strict";
import crypto from "crypto";
import fs from "fs";
import os from "os";
import path from "path";

const TOKEN = crypto.randomBytes(32).toString("hex");
process.env.PORTALCAST_FRONT_TOKEN = TOKEN;
process.env.SQLITE_DB_PATH = fs.mkdtempSync(path.join(os.tmpdir(), "pc-lists-from-rust-"));
process.env.LOG_LEVEL = "silent";
const { server: createServer } = require("@hapi/hapi") as typeof import("@hapi/hapi");
const { initDB } = require("../src/db") as typeof import("../src/db");
const lists = require("../src/content/listsFromRust") as typeof import("../src/content/listsFromRust");
const cache = require("../src/services/xtreamCache") as typeof import("../src/services/xtreamCache");
const storage = require("../src/infra/storage") as typeof import("../src/infra/storage");
const { registerListCalls } = require("../src/infra/listCalls") as typeof import("../src/infra/listCalls");
const { hideTitle, sweepStaleContent } = require("../src/content/metaEnrichment") as typeof import("../src/content/metaEnrichment");
const { rememberEpisode } = require("../src/content/episodeIndex") as typeof import("../src/content/episodeIndex");
const { forgetProfileLists } = require("../src/config/profileLists") as typeof import("../src/config/profileLists");
const { fetchAndCacheEpg } = require("../src/content/epg") as typeof import("../src/content/epg");
const { Genre } = require("../src/models/Genre") as typeof import("../src/models/Genre");
const { XtreamCache } = require("../src/models/XtreamCache") as typeof import("../src/models/XtreamCache");

let asked: [string, any][] = [];
let answer: (path: string, message: any) => any = () => ({ ok: true });
const front = async (_method: string, where: string, message: any) => { asked.push([where, message]); return answer(where, message); };
const FILMS = [{ num: 1, stream_id: 5 }, { num: 2, stream_id: 6 }];

before(async () => { await initDB(); });
beforeEach(async () => {
  lists.setListsForTest(null);
  await XtreamCache.destroy({ where: {} });
  await Genre.destroy({ where: {} });
  cache.clearXtreamMem();
  await cache.xtreamCache.set("vod_streams_10", FILMS);
  await storage.upsertGenre({ id: "10", title: "Films", profileId: 1 }, "movie");
  asked = [];
  answer = () => ({ ok: true });
  lists.setListsForTest(front as any);
});
after(() => lists.setListsForTest(null));

test("nothing here writes the lists; the rest of the cache is still this server's", async () => {
  const refused = /front door keeps/;
  for (const key of ["vod_streams_10", "series_list_1", "series_info_7", "portal_series_source@2", "vod_cats"]) {
    await assert.rejects(cache.xtreamCache.set(key, []), refused);
    await assert.rejects(cache.xtreamCache.delete(key), refused);
    assert.throws(() => cache.xtreamCache.setDeferred(key, []), refused);
  }
  await assert.rejects(storage.writeChannels([{ id: "1" }], 1), refused);
  await assert.rejects(storage.writeGenres([], "movie", 1), refused);
  await assert.rejects(storage.upsertGenres([], "movie", 1), refused);
  await assert.rejects(storage.upsertGenre({ id: "1" }, "movie"), refused);
  await assert.rejects(storage.deleteGenre({ id: "10", profileId: 1 }, "movie"), refused);
  await assert.rejects(storage.writeEpgCache({ timestamp: new Date(), data: {} }, 1), refused);
  assert.throws(() => rememberEpisode(1, 2, 3), refused);
  await cache.xtreamCache.set("tmdb_movie_5", { id: 1 });
  assert.equal(await Genre.count(), 1);
  assert.deepEqual(await cache.xtreamCache.get("vod_streams_10"), FILMS);
  assert.deepEqual(asked, []);
});

test("what is wanted is asked for", async () => {
  await cache.warmVodCache();
  await cache.warmSeriesCache();
  await cache.warmSeriesInfoCache();
  await cache.catchupScan();
  await cache.cleanupGenres();
  await fetchAndCacheEpg({ full: true });
  await forgetProfileLists(3, { emptyMark: true });
  assert.deepEqual(asked.map(([where, message]) => [where, message.task ?? message.profile]), [
    ["/lists/run", "films"], ["/lists/run", "series"], ["/lists/run", "info"], ["/lists/run", "catch_up"], ["/lists/run", "clean"], ["/lists/run", "guide"], ["/lists/forget", 3],
  ]);
  asked = [];
  // The comparison is the front door's.
  await sweepStaleContent();
  assert.deepEqual(asked, []);
  // A fresh list is read from the table; one that is not there is asked for.
  assert.deepEqual(await cache.getOrRefreshVodStreams("10"), FILMS);
  assert.deepEqual(asked, []);
  answer = () => ({ ok: [{ num: 1, series_id: 9 }] });
  assert.deepEqual(await cache.getOrRefreshSeriesList("11"), [{ num: 1, series_id: 9 }]);
  assert.deepEqual(asked, [["/lists/category", { series: true, id: "11" }]]);
});

test("a list older than a day is given as it is here, and the front door only looks for what is new", async () => {
  const old = new Date(Date.now() - 3600_000), later = new Date(Date.now() + 3600_000);
  const expires = async (expiresAt: Date) => { await XtreamCache.update({ expiresAt } as any, { where: { key: "vod_streams_10" } }); };
  const settled = () => new Promise((r) => setImmediate(r));
  await expires(old);
  cache.clearXtreamMem();
  const version = cache.xtreamCacheKeyVersion("vod_streams_10");
  assert.deepEqual(await cache.getOrRefreshVodStreams("10"), FILMS);
  assert.deepEqual(asked, [["/lists/refresh", { series: false, id: "10" }]]);
  assert.equal(cache.xtreamCacheKeyVersion("vod_streams_10"), version, "what was built from it stays");
  // Nothing was new, and it was looked for: its new time is read from the table.
  await settled();
  await expires(later);
  asked = [];
  assert.deepEqual(await cache.getOrRefreshVodStreams("10"), FILMS);
  assert.deepEqual(asked, []);
  // The provider is away, or nobody answers: the copy here stays, and the table is not read for every open.
  await expires(old);
  cache.clearXtreamMem();
  for (const without of [() => ({ ok: false }), () => { throw new Error("no front door"); }]) {
    answer = without;
    assert.deepEqual(await cache.getOrRefreshVodStreams("10"), FILMS);
    await settled();
    await XtreamCache.update({ value: "[]" } as any, { where: { key: "vod_streams_10" } });
    assert.deepEqual(await cache.getOrRefreshVodStreams("10"), FILMS, "from the copy");
    await settled();
  }
});

test("a question without a result fails as the provider's own", async () => {
  answer = () => ({ down: true });
  await assert.rejects(cache.fetchSeriesInfo(7), (e: any) => e.providerDown === true);
  answer = () => ({ failed: 404, paused: false });
  await assert.rejects(cache.fetchSeriesInfo(7), (e: any) => e.response.status === 404);
});

test("a hidden title is taken out by the front door, but for the list it takes it out of itself", async () => {
  answer = () => ({ ok: ["vod_streams_10"] });
  await hideTitle("movie_5", "10");
  assert.deepEqual(asked, [["/lists/hide", { id: "movie_5", categories: ["10"] }]]);
  asked = [];
  await hideTitle("movie_6", "10", "10");
  assert.deepEqual(asked, []);
});

test("copies in memory go when the front door says what it wrote, and only it may say so", async () => {
  const server = createServer({ port: 0 });
  const hidden: unknown[][] = [], swept: unknown[] = [];
  let enriched = 0;
  registerListCalls(server, {
    hide: async (...args) => { hidden.push(args); },
    enrich: async () => { enriched++; },
    sweep: async (compared, categories) => { swept.push([[...compared], [...categories]]); },
    providerSlot: () => 0,
  });
  const say = async (name: string, payload: object, token = TOKEN) =>
    server.inject({ method: "POST", url: `/__front/${name}`, payload, headers: { "x-portalcast-call": token } });

  assert.equal((await storage.readGenres("movie")).length, 1);
  const version = cache.xtreamCacheKeyVersion("vod_streams_10");
  // Written by the other program.
  await XtreamCache.update({ value: "[]" } as any, { where: { key: "vod_streams_10" } });
  await Genre.sequelize!.query("UPDATE genres SET title = 'Other'");
  assert.deepEqual(await cache.xtreamCache.get("vod_streams_10"), FILMS, "the copy");
  assert.equal((await say("lists-changed", { keys: ["vod_streams_10"], genres: true }, "x".repeat(64))).statusCode, 404);
  assert.deepEqual((await say("lists-changed", { keys: ["vod_streams_10"], genres: true })).result, { ok: true });
  assert.deepEqual(await cache.xtreamCache.get("vod_streams_10"), []);
  assert.equal((await storage.readGenres("movie"))[0].title, "Other");
  assert.notEqual(cache.xtreamCacheKeyVersion("vod_streams_10"), version);

  assert.deepEqual((await say("list-gone", { id: "movie_5", category: "10", slot: 0 })).result, { ok: true });
  assert.deepEqual((await say("list-gone", { id: "movie_5", category: "10", slot: 1 })).result, { ok: false }, "another profile's");
  assert.equal((await say("list-gone", { id: "movie_x", category: "10", slot: 0 })).statusCode, 400);
  assert.deepEqual(hidden, [["movie_5", "10", "10"]]);
  await say("lists-enrich", {});
  await say("lists-swept", { compared: ["10"], categories: ["10", "11"], slot: 0 });
  await say("lists-swept", { compared: ["10"], categories: ["10"], slot: 2 });
  assert.equal(enriched, 1);
  assert.deepEqual(swept, [[["10"], ["10", "11"]]]);
});
