// TMDB gives three outcomes: found, none, no answer (content/tmdb.ts Asked). Only the first two
// are stored by enrichment (content/metaEnrichment.ts resolveMeta); after no answer the title
// stays open (no enrichedAt, nothing cached), is still listed, and is asked again in a later
// run; 10 in a row without an answer end the pass. TMDB is replaced by a stand-in; the titles
// are invented. The tests share one server state and run in order.
import { test, mock } from "node:test";
import assert from "node:assert/strict";
import axios from "axios";
import { initDB } from "../src/db";
import { loadSettings, saveSetting } from "../src/config/settings";
import { ContentMeta } from "../src/models/ContentMeta";
import { Genre } from "../src/models/Genre";
import { xtreamCache } from "../src/services/xtreamCache";
import { logger } from "../src/infra/logger";
import { lookupMovie, lookupByTmdbId, fetchTvSeasonAsked, fetchMovieMeta, tmdbReachable } from "../src/content/tmdb";
import { AskState, enrichMovies, enrichLocalTitle, retryUnmatched, NO_ANSWER_LIMIT } from "../src/content/metaEnrichment";

// What the stand-in does with the next requests.
let mode: "down" | "401" | "429" | "500" | "ok" | "empty" | "refuse" | "proxy404" = "down"; // refuse: TMDB answers, but always refuses names with "Refused"
let asked = 0;
let searchHook: (() => Promise<void>) | null = null; // runs while a search is being answered
const detail = (id: number, title: string) => ({
  id, title, release_date: "2001-05-05", genres: [{ id: 18, name: "Drama" }], production_countries: [], original_language: "en",
  overview: `About ${title}`, poster_path: `/p${id}.jpg`, backdrop_path: null, vote_average: 7, vote_count: 100, imdb_id: null,
  credits: { cast: [], crew: [] }, keywords: { keywords: [] }, external_ids: { imdb_id: null }, videos: { results: [] },
  images: { logos: [], backdrops: [], posters: [] }, release_dates: { results: [] },
});
const fail = (status?: number) => { const e: any = new Error(status ? `status ${status}` : "ECONNRESET"); if (status) e.response = { status }; return e; };
async function standIn(url: string) {
  asked++;
  if (mode === "down") throw fail();
  if (mode === "proxy404") throw fail(404); // a proxy that answers 404 to everything
  if (searchHook && /\/search\//.test(url)) await searchHook();
  if (/\/configuration/.test(url)) return { data: { images: {} } };
  if (mode === "401" || mode === "429" || mode === "500") throw fail(Number(mode));
  if (mode === "refuse" && /Refused/.test(decodeURIComponent(url))) throw fail(422);
  const d = /\/movie\/(\d+)\?/.exec(url);
  if (d) return { data: detail(+d[1], `Zorblat ${d[1]}`) };
  if (/\/search\/movie/.test(url)) {
    if (mode === "empty") return { data: { results: [] } };
    const q = decodeURIComponent(/query=([^&]*)/.exec(url)![1]);
    const n = Number(/(\d+)$/.exec(q)?.[1] ?? 1);
    return { data: { results: [{ id: 5000 + n, title: q, release_date: "2001-05-05", popularity: 50, vote_count: 100 }] } };
  }
  if (/\/tv\/\d+\/season\/(\d+)/.test(url)) throw fail(404);
  throw fail(404);
}
const sleepless = () => mock.method(globalThis, "setTimeout", ((fn: any, _ms: any, ...a: any[]) => (setImmediate as any)(fn, ...a)) as any);

test("no key: no answer, and the stand-in is not even asked", async () => {
  (axios as any).get = standIn;
  await initDB();
  await loadSettings();
  asked = 0;
  const a = await lookupMovie("Zorblat 1");
  assert.equal(a.state, "unanswered");
  assert.match((a as any).reason, /no TMDB key/);
  assert.equal(asked, 0);
});

test("found, none and no answer are told apart (timeout, 401, 429, 5xx are no answer; 404 and an empty search are none)", async () => {
  await saveSetting("tmdbToken", "stand-in");
  for (const m of ["down", "401", "429", "500"] as const) {
    mode = m;
    const a = await lookupMovie("Zorblat 1");
    assert.equal(a.state, "unanswered", m);
    assert.ok(!JSON.stringify(a).includes("stand-in"), "the key is never in the reason");
  }
  mode = "empty";
  assert.equal((await lookupMovie("Zorblat 1")).state, "none");
  assert.equal(await fetchMovieMeta("Zorblat 1"), null, "the old shape still says null for none");
  mode = "ok";
  const f = await lookupMovie("Zorblat 1");
  assert.equal(f.state, "found");
  assert.equal((f as any).value.tmdbId, 5001);
  assert.equal((await lookupByTmdbId("movie", 77)).state, "found");
  // A TMDB id that does not exist is a clear none.
  const gone = mock.method(axios, "get", async () => { throw fail(404); });
  assert.equal((await lookupByTmdbId("movie", 1)).state, "none");
  assert.equal((await fetchTvSeasonAsked(1, 1)).state, "none");
  gone.mock.restore();
  (axios as any).get = standIn;
  mode = "429";
  assert.equal((await fetchTvSeasonAsked(1, 1)).state, "unanswered");
});

test("the pass count: an answer starts it again, 10 in a row end the pass with one log line and no key", async () => {
  mode = "down";
  const lines: string[] = [];
  const w = mock.method(logger, "warn", ((m: string) => { lines.push(String(m)); }) as any);
  const ask = new AskState("test");
  for (let i = 0; i < NO_ANSWER_LIMIT - 1; i++) await ask.missed("TMDB answered 429");
  ask.answered();
  for (let i = 0; i < NO_ANSWER_LIMIT - 1; i++) await ask.missed("TMDB answered 429");
  assert.equal(ask.stopped, false);
  await ask.missed("TMDB answered 429");
  await ask.missed("TMDB answered 429");
  assert.equal(ask.stopped, true);
  assert.equal(lines.length, 1);
  assert.ok(!lines[0].includes("stand-in"));
  w.mock.restore();
});

test("TMDB away: titles are still listed but stay open; the pass asks 10 times, not for every title", async () => {
  sleepless();
  mode = "down";
  asked = 0;
  await Genre.create({ id: "movie_5", title: "Drama", type: "movie", profileId: 1 } as any);
  const list = Array.from({ length: 14 }, (_, i) => ({ stream_id: 100 + i, name: `Zorblat ${i + 1}`, genres_str: "Drama" }));
  await xtreamCache.set("vod_streams_5", list);
  await enrichMovies(new AskState("test pass"));
  assert.equal(asked, NO_ANSWER_LIMIT + 1, "one request per title, one probe whether TMDB answers at all, then the pass ended");
  const rows: any[] = await ContentMeta.findAll({ where: {}, raw: true });
  assert.equal(rows.length, 14, "every title has a row: the lists show it");
  assert.ok(rows.every((r) => r.enrichedAt === null), "none counts as enriched");
  assert.ok(rows.every((r) => r.source === "provider" && r.tmdbId === null));
  assert.equal(await xtreamCache.get("tmdb_movie_100"), undefined, "no outcome cached");
  // Another run while TMDB is still away: titles already listed are not written again, 10 more requests at most.
  asked = 0;
  await enrichMovies(new AskState("test pass 2"));
  assert.equal(asked, NO_ANSWER_LIMIT + 1);
});

test("TMDB back: the open titles are asked again and stored; 'none' is stored once and never asked again", async () => {
  mode = "ok";
  asked = 0;
  await enrichMovies(new AskState("test pass 3"));
  const rows: any[] = await ContentMeta.findAll({ raw: true });
  assert.equal(rows.length, 14);
  assert.ok(rows.every((r) => r.enrichedAt !== null && r.source === "tmdb" && r.tmdbId), "found: stored with TMDB data");
  assert.equal(asked, 14 * 2, "a search and a details call per title");

  // A new title TMDB has nothing for: stored as none, and not asked again.
  mode = "empty";
  await xtreamCache.set("vod_streams_5", [...(await xtreamCache.get<any[]>("vod_streams_5"))!, { stream_id: 999, name: "Quixel Nothing", genres_str: "Drama" }]);
  asked = 0;
  await enrichMovies(new AskState("test pass 4"));
  const none: any = await ContentMeta.findByPk("movie_999", { raw: true });
  assert.ok(none.enrichedAt, "none is an outcome");
  assert.deepEqual(await xtreamCache.get("tmdb_movie_999"), { _not_found: true });
  const first = asked;
  assert.ok(first > 0);
  asked = 0;
  await enrichMovies(new AskState("test pass 5"));
  assert.equal(asked, 0, "found and none are not asked again");
});

test("a title TMDB always refuses does not stop the pass: when TMDB answers at all, the count starts again", async () => {
  mode = "refuse";
  asked = 0;
  const refused = Array.from({ length: 12 }, (_, i) => ({ stream_id: 300 + i, name: `Refused ${i + 1}`, genres_str: "Drama" }));
  const fine = Array.from({ length: 3 }, (_, i) => ({ stream_id: 400 + i, name: `Zorblat ${i + 21}`, genres_str: "Drama" }));
  await xtreamCache.set("vod_streams_5", [...refused, ...fine]);
  const ask = new AskState("refused pass");
  await enrichMovies(ask);
  assert.equal(ask.stopped, false);
  for (const f of fine) assert.ok(((await ContentMeta.findByPk(`movie_${f.stream_id}`, { raw: true })) as any).enrichedAt, "a later title was asked");
  for (const r of refused) assert.equal(((await ContentMeta.findByPk(`movie_${r.stream_id}`, { raw: true })) as any).enrichedAt, null, "a refused one stays open");
});

test("a fix-up step reports false only when the pass was stopped; kept answers stay when there is no new one", async () => {
  mode = "refuse";
  await xtreamCache.set("tmdb_movie_800", { _not_found: true });
  await ContentMeta.upsert({ id: "movie_800", type: "movie", name: "Refused Unmatched 2001", portalCategoryId: "5", year: "", enrichedAt: new Date() } as any);
  assert.equal(await retryUnmatched(), undefined, "one title refused does not repeat the step");
  assert.deepEqual(await xtreamCache.get("tmdb_movie_800"), { _not_found: true }, "the kept answer is back");
  await ContentMeta.destroy({ where: { id: "movie_800" } });
  // TMDB away for every title: the pass stops, the step is not finished.
  mode = "down";
  for (let i = 0; i < 12; i++) await ContentMeta.upsert({ id: `movie_81${i}`, type: "movie", name: `Zorblat Unmatched ${i} 2001`, portalCategoryId: "5", year: "", enrichedAt: new Date() } as any);
  assert.equal(await retryUnmatched(), false);
  mode = "empty";
  assert.equal(await retryUnmatched(), undefined);
});

test("a local title: no answer changes nothing (pinned id or an existing row), a first title without a pin is listed open", async () => {
  mode = "429";
  asked = 0;
  const id = "local_noanswer_1";
  const key = `tmdb_local_${id}_77`;
  // Pinned, not in the catalog yet: stored open from the basic data (listed), no search by name, nothing cached.
  assert.equal(await enrichLocalTitle({ contentId: id, type: "movie", name: "Zorblat Home Movie", year: null, tmdbId: 77 }), undefined);
  assert.equal(asked, 1, "the pinned id only, no name search");
  assert.equal(((await ContentMeta.findByPk(id, { raw: true })) as any).enrichedAt, null);
  assert.equal(await xtreamCache.get(key), undefined);
  mode = "ok";
  assert.equal(await enrichLocalTitle({ contentId: id, type: "movie", name: "Zorblat Home Movie", year: null, tmdbId: 77 }), 77);
  const before: any = await ContentMeta.findByPk(id, { raw: true });
  assert.ok(before.enrichedAt && before.poster, "asked again later: stored with TMDB data");
  // Matched title, TMDB away on a rescan: poster and match stay.
  mode = "429";
  await assert.rejects(enrichLocalTitle({ contentId: id, type: "movie", name: "Zorblat Home Movie", year: null }), /does not answer/);
  await assert.rejects(enrichLocalTitle({ contentId: id, type: "movie", name: "Zorblat Home Movie", year: null, tmdbId: 78 }), /does not answer/);
  const after: any = await ContentMeta.findByPk(id, { raw: true });
  assert.equal(after.poster, before.poster);
  assert.equal(Number(after.tmdbId), 77);
  // A new title without a pin is stored open, so it is listed.
  await enrichLocalTitle({ contentId: "local_noanswer_3", type: "movie", name: "Zorblat Fresh", year: null });
  assert.equal(((await ContentMeta.findByPk("local_noanswer_3", { raw: true })) as any).enrichedAt, null);
  // A pinned id TMDB does not have is none: stored, kept.
  (axios as any).get = async () => { throw fail(404); };
  assert.equal(await enrichLocalTitle({ contentId: "local_noanswer_2", type: "movie", name: "Quixel Nothing", year: null, tmdbId: 12 }), undefined);
  assert.deepEqual(await xtreamCache.get("tmdb_local_local_noanswer_2_12"), { _not_found: true });
  assert.ok((await ContentMeta.findByPk("local_noanswer_2", { raw: true }) as any).enrichedAt);
  (axios as any).get = standIn;
});

test("without a TMDB key a new local title is listed as before (no error)", async () => {
  await saveSetting("tmdbToken", "");
  asked = 0;
  assert.equal(await enrichLocalTitle({ contentId: "local_nokey_1", type: "movie", name: "Zorblat Jelly", year: null }), undefined);
  assert.equal(await enrichLocalTitle({ contentId: "local_nokey_2", type: "movie", name: "Zorblat Jelly Two", year: null, tmdbId: 5 }), undefined);
  assert.equal(asked, 0);
  for (const n of [1, 2]) assert.equal(((await ContentMeta.findByPk(`local_nokey_${n}`, { raw: true })) as any).enrichedAt, null);
  // Unmatched and stored: a rescan without a key does not fail.
  assert.equal(await enrichLocalTitle({ contentId: "local_nokey_1", type: "movie", name: "Zorblat Jelly", year: null }), undefined);
});

test("a 404 on a search is no answer (a proxy), a 404 on an id stays none", async () => {
  await saveSetting("tmdbToken", "stand-in");
  mode = "proxy404";
  assert.equal((await lookupMovie("Zorblat 1")).state, "unanswered");
  assert.equal((await lookupByTmdbId("movie", 5)).state, "none");
  assert.equal(await tmdbReachable(), false, "a 404 on /configuration is not an answer either");
  mode = "ok";
  assert.equal(await tmdbReachable(), true);
});

test("a Fix match made while TMDB is being asked is not overwritten", async () => {
  mode = "ok";
  const pinned = (await lookupByTmdbId("movie", 777)) as any;
  await ContentMeta.upsert({ id: "movie_950", type: "movie", name: "Zorblat 1", portalCategoryId: "5", year: "2001", poster: "pinned.jpg", tmdbId: 777, source: "tmdb" } as any);
  await xtreamCache.set("vod_streams_5", [{ stream_id: 950, name: "Zorblat 1", genres_str: "Drama" }]);
  // The admin pins the title (and its answer is cached) while the search is on its way.
  searchHook = async () => { await ContentMeta.update({ tmdbIdLocked: 777 }, { where: { id: "movie_950" } }); await xtreamCache.set("tmdb_movie_950", pinned.value); };
  await enrichMovies(new AskState("race"));
  searchHook = null;
  const row: any = await ContentMeta.findByPk("movie_950", { raw: true });
  assert.equal(Number(row.tmdbId), 777);
  assert.equal(Number(row.tmdbIdLocked), 777);
  assert.equal(((await xtreamCache.get("tmdb_movie_950")) as any).tmdbId, 777, "the pinned answer is not replaced by the pass's");
  // A pin that stands from the start: the title is looked up by the pin, not by the name the search answers 5001 for.
  await ContentMeta.update({ tmdbIdLocked: 777, enrichedAt: null } as any, { where: { id: "movie_950" } });
  await xtreamCache.delete("tmdb_movie_950");
  await enrichMovies(new AskState("race 2"));
  const again: any = await ContentMeta.findByPk("movie_950", { raw: true });
  assert.equal(Number(again.tmdbId), 777);
});

test("a fix-up step is not done when titles had no list entry or more than 2 % (at least 10) got no answer", async () => {
  const { fixYearMismatches, tooManyOpen } = await import("../src/content/metaEnrichment");
  assert.equal(tooManyOpen(9, 100), false, "fewer than 10");
  assert.equal(tooManyOpen(10, 1000), false, "2 % or less");
  assert.equal(tooManyOpen(10, 400), true);
  // A matched title whose name year and stored year disagree, with no entry in the provider's list: left, the step stays open.
  await xtreamCache.set("vod_streams_5", []);
  await ContentMeta.upsert({ id: "movie_960", type: "movie", name: "Quixel Karz 2002", portalCategoryId: "5", year: "1980", tmdbId: 55, source: "tmdb" } as any);
  mode = "ok";
  assert.equal(await fixYearMismatches(), false);
  assert.equal(Number(((await ContentMeta.findByPk("movie_960", { raw: true })) as any).tmdbId), 55, "the title is left as it is");
});
