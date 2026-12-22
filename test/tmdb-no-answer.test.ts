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
import { lookupMovie, lookupByTmdbId, fetchTvSeasonAsked, fetchMovieMeta } from "../src/content/tmdb";
import { AskState, enrichMovies, enrichLocalTitle, NO_ANSWER_LIMIT } from "../src/content/metaEnrichment";

// What the stand-in does with the next requests.
let mode: "down" | "401" | "429" | "500" | "ok" | "empty" = "down";
let asked = 0;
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
  if (mode === "401" || mode === "429" || mode === "500") throw fail(Number(mode));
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

test("the pass count: an answer starts it again, 10 in a row end the pass with one log line and no key", () => {
  const lines: string[] = [];
  const w = mock.method(logger, "warn", ((m: string) => { lines.push(String(m)); }) as any);
  const ask = new AskState("test");
  for (let i = 0; i < NO_ANSWER_LIMIT - 1; i++) ask.missed("TMDB answered 429");
  ask.answered();
  for (let i = 0; i < NO_ANSWER_LIMIT - 1; i++) ask.missed("TMDB answered 429");
  assert.equal(ask.stopped, false);
  ask.missed("TMDB answered 429");
  ask.missed("TMDB answered 429");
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
  assert.equal(asked, NO_ANSWER_LIMIT, "one request per title, then the pass ended");
  const rows: any[] = await ContentMeta.findAll({ where: {}, raw: true });
  assert.equal(rows.length, 14, "every title has a row: the lists show it");
  assert.ok(rows.every((r) => r.enrichedAt === null), "none counts as enriched");
  assert.ok(rows.every((r) => r.source === "provider" && r.tmdbId === null));
  assert.equal(await xtreamCache.get("tmdb_movie_100"), undefined, "no outcome cached");
  // Another run while TMDB is still away: titles already listed are not written again, 10 more requests at most.
  asked = 0;
  await enrichMovies(new AskState("test pass 2"));
  assert.equal(asked, NO_ANSWER_LIMIT);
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

test("a local title with a pinned TMDB id: no answer leaves it open, the next try stores it", async () => {
  mode = "429";
  asked = 0;
  const id = "local_noanswer_1";
  const key = `tmdb_local_${id}_77`;
  const got = await enrichLocalTitle({ contentId: id, type: "movie", name: "Zorblat Home Movie", year: null, tmdbId: 77 });
  assert.equal(got, undefined);
  const open: any = await ContentMeta.findByPk(id, { raw: true });
  assert.ok(open, "still listed");
  assert.equal(open.enrichedAt, null);
  assert.equal(await xtreamCache.get(key), undefined);
  mode = "ok";
  assert.equal(await enrichLocalTitle({ contentId: id, type: "movie", name: "Zorblat Home Movie", year: null, tmdbId: 77 }), 77);
  const done: any = await ContentMeta.findByPk(id, { raw: true });
  assert.ok(done.enrichedAt);
  // A pinned id TMDB does not have is none: stored, kept.
  mode = "ok";
  (axios as any).get = async () => { throw fail(404); };
  assert.equal(await enrichLocalTitle({ contentId: "local_noanswer_2", type: "movie", name: "Quixel Nothing", year: null, tmdbId: 12 }), undefined);
  assert.deepEqual(await xtreamCache.get("tmdb_local_local_noanswer_2_12"), { _not_found: true });
  assert.ok((await ContentMeta.findByPk("local_noanswer_2", { raw: true }) as any).enrichedAt);
  (axios as any).get = standIn;
});
