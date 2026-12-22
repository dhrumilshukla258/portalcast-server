// A title that seems gone (metaEnrichment.ts hideTitle, the sweep, routes/stalkerV2/openTitle.ts): opening
// it only hides it. What viewers have of it stays until the sweep has compared the lists and the provider
// says again that there is none; a title that comes back has its progress.
import { test, before, beforeEach } from "node:test";
import assert from "node:assert/strict";
import fs from "fs";
import os from "os";
import path from "path";

process.env.SQLITE_DB_PATH = fs.mkdtempSync(path.join(os.tmpdir(), "pc-title-gone-"));
process.env.LOG_LEVEL = "fatal";
const { initDB, sequelize } = require("../src/db") as typeof import("../src/db");
const { hideTitle, sweepStaleContent, enrichMovies, AskState } = require("../src/content/metaEnrichment") as typeof import("../src/content/metaEnrichment");
const { xtreamCache } = require("../src/services/xtreamCache") as typeof import("../src/services/xtreamCache");
const { serverManager } = require("../src/serverManager") as typeof import("../src/serverManager");
const { setActiveSlot } = require("../src/config/profileSlots") as typeof import("../src/config/profileSlots");
const { initialConfig } = require("../src/config/server") as typeof import("../src/config/server");
const { SLOT_SPAN, ofOtherProfile } = require("../src/providers/profileIds") as typeof import("../src/providers/profileIds");
const { askTitle, otherProfiles, stillOurs } = require("../src/routes/stalkerV2/openTitle") as typeof import("../src/routes/stalkerV2/openTitle");
const { detailCacheKey, getActiveProfileId, keptDetail, servesDetail } = require("../src/routes/stalkerV2/shared") as typeof import("../src/routes/stalkerV2/shared");
const { XtreamClient } = require("../src/providers/xtream-client") as typeof import("../src/providers/xtream-client");
const { M3uProvider } = require("../src/providers/m3u/provider") as typeof import("../src/providers/m3u/provider");
const { ContentMeta } = require("../src/models/ContentMeta") as typeof import("../src/models/ContentMeta");
const { Genre } = require("../src/models/Genre") as typeof import("../src/models/Genre");
const { UserProgress } = require("../src/models/UserProgress") as typeof import("../src/models/UserProgress");
const { SystemConfig } = require("../src/models/SystemConfig") as typeof import("../src/models/SystemConfig");
const { saveProgress } = require("../src/content/viewers") as typeof import("../src/content/viewers");

const item = (id: number) => ({ id: String(id), name: `Film ${id}`, cmd: `/media/${id}.mpg`, category_id: "10" });
/** What the portal lists in category 10, what it says when asked for a title, and its own count. */
let listed: number[] = [], there: number[] = [], total: number | null = null, down = false, noTotal = false;
const provider = {
  getMovies: async ({ page, movieId }: any) => {
    if (movieId) {
      if (down) throw new Error("timeout of 1ms exceeded");
      if (noTotal) return { js: { data: there.includes(Number(movieId)) ? [item(Number(movieId))] : [] } };
      return { js: { total_items: 0, data: there.includes(Number(movieId)) ? [item(Number(movieId))] : [] } };
    }
    return { js: { total_items: total ?? listed.length, data: page === 1 ? listed.map(item) : [] } };
  },
};
const progressOf = (mediaId: string) => UserProgress.count({ where: { mediaId } });
const inList = async () => ((await xtreamCache.get<any[]>("vod_streams_10")) ?? []).map((m) => Number(m.stream_id)).sort();
/** As if the titles waiting had been hidden eight days ago. */
const aWeekLater = async () => {
  const row = (await SystemConfig.findByPk("hidden_titles"))!;
  const value = Object.fromEntries(Object.entries(row.value as any).map(([id, h]: [string, any]) => [id, { ...h, at: h.at - 8 * 86_400_000 }]));
  await SystemConfig.upsert({ key: "hidden_titles", value } as any);
};
const waiting = async () => Object.keys(((await SystemConfig.findByPk("hidden_titles"))?.value as any) ?? {});

before(async () => {
  await initDB();
  await Genre.create({ id: "1_movie_10", title: "Films", type: "movie", profileId: 1 } as any);
});
beforeEach(async () => {
  setActiveSlot(0);
  Object.assign(serverManager as any, { provider, slot: 0 });
  listed = [1, 2, 3]; there = [1, 2, 3]; total = null; down = false; noTotal = false;
  await ContentMeta.destroy({ where: {} });
  for (const id of [1, 2, 3]) await ContentMeta.create({ id: `movie_${id}`, type: "movie", name: `Film ${id}`, portalCategoryId: "10", groupKey: `movie:${id}`, isRepresentative: true } as any);
  await xtreamCache.set("vod_streams_10", [1, 2, 3].map((id) => ({ stream_id: id, name: `Film ${id}` })));
  for (const user of [1, 2]) for (const id of [2, 3]) await saveProgress(user, 1, `movie_${id}`, 60, false, {});
});

test("opening a title that is not found hides it and keeps everyone's progress", async () => {
  await hideTitle("movie_2", "99");
  assert.equal(await ContentMeta.findByPk("movie_2"), null);
  assert.deepEqual(await inList(), [1, 3], "its own category's list too");
  assert.equal(await progressOf("movie_2"), 2);
  assert.deepEqual(await waiting(), ["movie_2"]);
});

test("a title that is there after all is listed again by the sweep, with its progress", async () => {
  await hideTitle("movie_2", "10");
  await sweepStaleContent();
  assert.deepEqual(await inList(), [1, 2, 3]);
  assert.equal(await progressOf("movie_2"), 2);
  assert.deepEqual(await waiting(), []);
});

test("the sweep ends the progress of a hidden title after a week, and only when the provider says again that there is none", async () => {
  listed = [1, 3]; there = [1, 3];
  await hideTitle("movie_2", "10");
  await sweepStaleContent();
  assert.equal(await progressOf("movie_2"), 2, "hidden today");
  await aWeekLater();
  down = true;
  await sweepStaleContent();
  assert.equal(await progressOf("movie_2"), 2, "no answer");
  assert.deepEqual(await waiting(), ["movie_2"]);
  down = false;
  await sweepStaleContent();
  assert.equal(await progressOf("movie_2"), 0);
  assert.equal(await progressOf("movie_3"), 2);
  assert.deepEqual(await waiting(), []);
});

test("a title that moved to another category keeps its progress", async () => {
  listed = [1, 3];
  await sweepStaleContent();
  assert.deepEqual(await inList(), [1, 3]);
  assert.equal(await progressOf("movie_2"), 2);
});

test("a scan that breaks off removes nothing", async () => {
  listed = [1]; total = 2;
  await sweepStaleContent();
  assert.deepEqual(await inList(), [1, 2, 3]);
  assert.equal(await progressOf("movie_2"), 2);
});

test("another profile's title is not touched", async () => {
  setActiveSlot(1);
  await hideTitle("movie_2", "10");
  assert.ok(await ContentMeta.findByPk("movie_2"));
  assert.equal(ofOtherProfile(String(SLOT_SPAN + 5), 1), false);
  assert.equal(otherProfiles("5", undefined, "0"), true);
  assert.equal(otherProfiles(String(SLOT_SPAN + 5), "12345:2", "0", ""), false);
});

test("an empty answer for one category is not the last word", async () => {
  initialConfig.providerType = "stalker";
  const empty = { js: { data: [] } }, found = { js: { data: [item(5)] } };
  const run = async (answers: Record<string, any>, category: string, whole = true) => {
    const asked: string[] = [];
    const said = await askTitle(async (c) => { asked.push(c); if (answers[c] instanceof Error) throw answers[c]; return answers[c]; }, category, whole);
    return [asked, said.gone, said.res];
  };
  assert.deepEqual(await run({ 10: empty, "*": found }, "10"), [["10", "*"], false, found], "a stale category");
  assert.deepEqual(await run({ 10: empty, "*": empty }, "10"), [["10", "*"], true, empty]);
  assert.deepEqual(await run({ "*": empty }, "*"), [["*"], true, empty]);
  assert.deepEqual(await run({ 10: empty, "*": new Error("no") }, "10"), [["10", "*"], false, empty]);
  assert.deepEqual(await run({ 10: empty, "*": { js: false } }, "10"), [["10", "*"], false, empty]);
  for (const res of [{ js: [] }, { js: null }, null]) assert.deepEqual(await run({ 10: res }, "10"), [["10"], false, res], "no list");
  assert.deepEqual(await run({ 10: empty }, "10", false), [["10"], false, empty], "a season, or a later page");
  initialConfig.providerType = "xtream";
  assert.deepEqual(await run({ 10: empty }, "10"), [["10"], true, empty], "it knows no categories here");
  initialConfig.providerType = "stalker";
});

test("an answer is a profile's only while it and its provider are the active ones", async () => {
  const active = (await getActiveProfileId()) || 0;
  assert.equal(await stillOurs(active, 0), true);
  assert.equal(await stillOurs(active + 7, 0), false);
  assert.equal(await stillOurs(active, 1), false);
  setActiveSlot(1);
  assert.equal(await stillOurs(active, 0), false);
  assert.equal(await stillOurs(active, 1), false, "the provider is not changed yet");
});

test("the specials never share a kept answer with the season list", () => {
  assert.equal(detailCacheKey("series", { movieId: "5", seasonId: "0" }), null);
  assert.equal(detailCacheKey("series", { movieId: "5", seasonId: 0 }), "series-detail-v2:5:0:1");
  const episodes = { data: [{ id: "1", is_episode: 1 }] }, seasons = { data: [{ id: "1" }] };
  assert.equal(servesDetail({ origin: "x", response: episodes }), false);
  assert.equal(servesDetail({ origin: "x", response: seasons }), true);
  assert.equal(servesDetail({ origin: "x", response: episodes }, "7"), true);
  assert.equal(servesDetail(keptDetail("x", episodes)), true, "a title that has no seasons");
  assert.deepEqual(keptDetail("x", episodes, "7"), { origin: "x", response: episodes });
});

test("a provider that fails is not a provider without the title", async () => {
  const client = new XtreamClient() as any;
  const about = (answer: unknown) => { client.makeRequest = async () => { if (answer instanceof Error) throw answer; return answer; }; };
  const film = { category: "*", page: 1, movieId: 5 } as any, season = { ...film, seasonId: 1 }, episode = { ...season, episodeId: 7 };
  for (const wrong of [new Error("Request failed with status code 500"), { user_info: { auth: 0 } }, "<html>", "", null, {}]) {
    about(wrong);
    await assert.rejects(client.getMovies(film));
    await assert.rejects(client.getMovies(episode));
    await assert.rejects(client.getSeries(film));
    await assert.rejects(client.getSeries(season));
  }
  for (const none of [[], { seasons: [], info: {}, episodes: [] }]) {
    about(none);
    assert.deepEqual((await client.getSeries(film)).js.data, []);
    assert.deepEqual((await client.getSeries(season)).js.data, []);
  }
  about([]);
  assert.deepEqual((await client.getMovies(film)).js.data, []);

  (initialConfig as any).m3uUrl = "";
  const playlist = new M3uProvider();
  await assert.rejects(playlist.getMovies(film));
  await assert.rejects(playlist.getSeries(film));
  await assert.rejects(playlist.getMovies({ category: "*", page: 1 }), /could not be loaded/);
});

test("an empty list without total_items is not certain: progress stays and the note waits", async () => {
  listed = [1, 3]; there = [1, 3];
  await hideTitle("movie_2", "10");
  await aWeekLater();
  noTotal = true;
  await sweepStaleContent();
  assert.equal(await progressOf("movie_2"), 2);
  assert.deepEqual(await waiting(), ["movie_2"]);
});

test("a second hide starts the week again, and a title that is stored again has no note", async () => {
  listed = [1, 3]; there = [1, 3];
  await hideTitle("movie_2", "10");
  await aWeekLater();
  // Back (its row is made again), then hidden again: the week counts from now.
  await ContentMeta.create({ id: "movie_2", type: "movie", name: "Film 2", portalCategoryId: "10", groupKey: "movie:2" } as any);
  await hideTitle("movie_2", "10");
  await sweepStaleContent();
  assert.equal(await progressOf("movie_2"), 2, "hidden again today");
  const at = ((await SystemConfig.findByPk("hidden_titles"))!.value as any).movie_2.at;
  assert.ok(Date.now() - at < 60_000);
  // Enrichment stores it again: the note goes.
  listed = [1, 2, 3];
  await xtreamCache.set("vod_streams_10", listed.map(item).map((m) => ({ ...m, stream_id: Number(m.id) })));
  await enrichMovies(new AskState("back"));
  assert.deepEqual(await waiting(), []);
});

test("a pass that read its list before a title was hidden does not make its row again; one that reads it in a list later does", async () => {
  // Titles 1 (nobody has progress of it) and 2 are hidden while the pass has its list in hand.
  await ContentMeta.destroy({ where: {} });
  const get = xtreamCache.get;
  let isRead = false;
  (xtreamCache as any).get = async (key: string) => {
    const list = await get.call(xtreamCache, key);
    if (key === "vod_streams_10" && !isRead) {
      isRead = true;
      await new Promise((r) => setTimeout(r, 5));
      for (const id of [1, 2]) await hideTitle(`movie_${id}`, "10");
    }
    return list;
  };
  try { await enrichMovies(new AskState("before")); } finally { (xtreamCache as any).get = get; }
  assert.deepEqual((await ContentMeta.findAll({ raw: true })).map((row: any) => row.id), ["movie_3"]);
  assert.deepEqual(await waiting(), ["movie_2"]);
  assert.equal(await progressOf("movie_2"), 2);

  // The provider lists them again.
  await new Promise((r) => setTimeout(r, 5));
  await xtreamCache.set("vod_streams_10", [1, 2, 3].map((id) => ({ stream_id: id, name: `Film ${id}` })));
  await enrichMovies(new AskState("later"));
  assert.equal(await ContentMeta.count(), 3);
  assert.deepEqual(await waiting(), []);
  assert.equal(await SystemConfig.findByPk("hidden_at:movie_1"), null);
});

test("a title a scan hides is not made again from the list the scan has not written yet", async () => {
  await hideTitle("movie_1", "10", "10");
  assert.deepEqual(await inList(), [1, 2, 3], "whoever scans takes it out");
  await enrichMovies(new AskState("meanwhile"));
  assert.equal(await ContentMeta.findByPk("movie_1"), null);
});

test("closing", async () => { await sequelize.close(); });
