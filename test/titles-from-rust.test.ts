// The titles when the Rust front door keeps them (content/titlesFromRust.ts, infra/titleSideCalls.ts): nothing here
// writes them, what is wanted is asked for, and the version is the one it says, after the copies here are gone.
import { test, before, beforeEach, after } from "node:test";
import assert from "node:assert/strict";
import crypto from "crypto";
import fs from "fs";
import os from "os";
import path from "path";

const TOKEN = crypto.randomBytes(32).toString("hex");
process.env.PORTALCAST_FRONT_TOKEN = TOKEN;
process.env.SQLITE_DB_PATH = fs.mkdtempSync(path.join(os.tmpdir(), "pc-titles-from-rust-"));
process.env.LOG_LEVEL = "silent";
const { server: createServer } = require("@hapi/hapi") as typeof import("@hapi/hapi");
const { initDB, sequelize } = require("../src/db") as typeof import("../src/db");
const { loadSettings, saveSetting } = require("../src/config/settings") as typeof import("../src/config/settings");
const titles = require("../src/content/titlesFromRust") as typeof import("../src/content/titlesFromRust");
const cache = require("../src/services/xtreamCache") as typeof import("../src/services/xtreamCache");
const enrichment = require("../src/content/metaEnrichment") as typeof import("../src/content/metaEnrichment");
const people = require("../src/content/people") as typeof import("../src/content/people");
const { scanLibraries } = require("../src/content/library/scanner") as typeof import("../src/content/library/scanner");
const { keepSeason } = require("../src/content/tmdbEpisodes") as typeof import("../src/content/tmdbEpisodes");
const { syncImdbRatings } = require("../src/content/imdbRatings") as typeof import("../src/content/imdbRatings");
const { fillProviderDates } = require("../src/content/providerDates") as typeof import("../src/content/providerDates");
const { catalogAnswerVersion, bumpAnswerInputs } = require("../src/infra/answerVersion") as typeof import("../src/infra/answerVersion");
const { registerTitleSideCalls } = require("../src/infra/titleSideCalls") as typeof import("../src/infra/titleSideCalls");
const { clearDiscoverCache, getCached, setCached } = require("../src/services/discoverCache") as typeof import("../src/services/discoverCache");
const { ContentMeta } = require("../src/models/ContentMeta") as typeof import("../src/models/ContentMeta");
const { ContentGenre } = require("../src/models/ContentGenre") as typeof import("../src/models/ContentGenre");
const { Library } = require("../src/models/Library") as typeof import("../src/models/Library");
const { SystemConfig } = require("../src/models/SystemConfig") as typeof import("../src/models/SystemConfig");
const { XtreamCache } = require("../src/models/XtreamCache") as typeof import("../src/models/XtreamCache");

let asked: [string, any][] = [];
let answer: (path: string, message: any) => any = () => ({ ok: true });
const front = async (_method: string, where: string, message: any) => { asked.push([where, message]); return answer(where, message); };
const refused = /front door keeps/;
const tick = () => new Promise((r) => setTimeout(r, 20));

before(async () => { await initDB(); await loadSettings(); });
beforeEach(async () => {
  titles.setTitlesForTest(null);
  await ContentMeta.destroy({ where: {} });
  await XtreamCache.destroy({ where: {} });
  cache.clearXtreamMem();
  await ContentMeta.create({ id: "movie_5", type: "movie", name: "Glass Orchard", portalCategoryId: "1" } as any);
  await cache.xtreamCache.set("tmdb_movie_5", { id: 1 });
  titles.setTitlesForTest(front as any);
  await tick();
  asked = [];
  answer = () => ({ ok: true });
});
after(() => titles.setTitlesForTest(null));

test("no way of writing titles is left open here", async () => {
  await assert.rejects(ContentMeta.create({ id: "movie_6", type: "movie", name: "x" } as any), refused);
  await assert.rejects(ContentMeta.upsert({ id: "movie_5", type: "movie", name: "x" } as any), refused);
  await assert.rejects(ContentMeta.update({ name: "x" }, { where: { id: "movie_5" } }), refused);
  await assert.rejects(ContentMeta.destroy({ where: { id: "movie_5" } }), refused);
  const row = (await ContentMeta.findByPk("movie_5"))!;
  await assert.rejects(row.update({ name: "x" } as any), refused);
  await assert.rejects(row.destroy(), refused);
  await assert.rejects(ContentGenre.bulkCreate([{ contentId: "movie_5", value: "Drama" }] as any), refused);
  await assert.rejects(Library.create({ name: "x", kind: "movies", folders: [] } as any), refused);
  for (const key of ["tmdb_movie_5", "tmdb_tv_season_1_1", "tmdb_local_movie_L1_search", "tvmaze_series_series_1", "channel_logos_tmdb"]) {
    await assert.rejects(cache.xtreamCache.set(key, {}), refused, key);
    await assert.rejects(cache.xtreamCache.delete(key), refused, key);
  }
  for (const key of ["hidden_titles", "kept_title:movie_5", "meta_fixup_steps", "title_merges", "episode_watch"]) {
    await assert.rejects(SystemConfig.upsert({ key, value: {} } as any), refused, key);
    await assert.rejects(SystemConfig.destroy({ where: { key } }), refused, key);
  }
  for (const write of [
    () => people.tidyPeople(), () => people.mergeNameOnlyPeople(), () => people.storePeople("movie:1", []), () => people.storeTitleGenders("movie:1", new Map()),
    () => enrichment.recomputeRepresentatives(), () => enrichment.sweepHiddenProgress(new Set(), new Set()), () => syncImdbRatings(true), () => fillProviderDates(),
  ]) await assert.rejects(write(), refused);
  // Other owners' rows are still written.
  await SystemConfig.upsert({ key: "title_words_1", value: {} } as any);
  await cache.xtreamCache.set("vod_info_1", {});
  assert.equal((await ContentMeta.findByPk("movie_5", { raw: true }))!.name, "Glass Orchard");
  assert.deepEqual(asked, []);
});

test("what is wanted is asked for", async () => {
  await enrichment.hideTitle("movie_5", "1");
  await enrichment.enrichContentMeta({ includeBackdropBackfill: true });
  await scanLibraries();
  await keepSeason(7, 2, null);
  answer = () => ({ ok: { id: 3, name: "Ann Actor" } });
  assert.deepEqual(await people.personDetails(3, async () => { throw new Error("TMDB is not asked here"); }), { id: 3, name: "Ann Actor" });
  assert.deepEqual(asked, [
    ["/titles/hide", { id: "movie_5", category: "1", slot: 0 }], ["/titles/enrich", { backdrops: true }], ["/titles/scan", {}],
    ["/titles/season", { key: ["tmdb_tv_season", 7, 2].join("_"), value: { _none: true } }], ["/titles/person", { id: 3 }],
  ]);
  answer = () => ({ ok: false });
  await assert.rejects(enrichment.hideTitle("movie_5", "1"), /not hidden/);
});

test("the version is the front door's, taken once the copies here are gone", async () => {
  await saveSetting("catalogSnapshot", true);
  const server = createServer({ port: 0 });
  registerTitleSideCalls(server);
  const say = (payload: object, token = TOKEN) => server.inject({ method: "POST", url: "/__front/titles-changed", payload, headers: { "x-portalcast-call": token } });
  assert.equal(await catalogAnswerVersion(), null);
  assert.equal((await say({ count: 1 }, "x".repeat(64))).statusCode, 404);
  assert.equal((await say({})).statusCode, 400);

  setCached("facets", 1);
  await sequelize.query("UPDATE xtream_cache SET value = '{\"id\":2}' WHERE key = 'tmdb_movie_5'");
  assert.deepEqual(await cache.xtreamCache.get("tmdb_movie_5"), { id: 1 }, "the copy");
  asked = [];
  assert.equal((await say({ count: 2, titles: true, kept: true, version: "b.7.0.1.1", file: null })).statusCode, 200);
  assert.equal(await catalogAnswerVersion(), "b.7.0.1.1");
  assert.equal(getCached("facets"), undefined);
  assert.deepEqual(await cache.xtreamCache.get("tmdb_movie_5"), { id: 2 });
  await tick();
  assert.deepEqual(asked.filter(([where]) => where === "/titles/note"), [], "what it said itself is not told back");
  // Overtaken on the way.
  await say({ count: 1, kept: true, version: "b.6.0.1.1", file: null });
  assert.equal(await catalogAnswerVersion(), "b.7.0.1.1");
});

test("what only this server sees moves the version, many at once as one", async () => {
  for (let i = 0; i < 5; i++) bumpAnswerInputs("media");
  clearDiscoverCache();
  await titles.noteVersion("override");
  await tick();
  const notes = asked.filter(([where]) => where === "/titles/note").map(([, message]) => message.what);
  assert.deepEqual(notes.sort(), ["media", "override"]);
  // It cannot be told: no version is better than an old one.
  titles.setVersionFromRust("b.7.0.1.1");
  answer = () => { throw new Error("away"); };
  await titles.noteVersion("override");
  assert.equal(titles.versionFromRust(), null);
});
