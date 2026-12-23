// A title that loses its TMDB match drops the old id; hiding a title keeps the admin's art locks and
// TMDB pin aside (system_config "kept_title:<id>") and gives them back with the row; the version
// shown after a hide follows "My Library first". TMDB is replaced; titles are invented.
import { test } from "node:test";
import assert from "node:assert/strict";
import fs from "fs";
import path from "path";
import axios from "axios";
import { initDB } from "../src/db";
import { loadSettings, saveSetting } from "../src/config/settings";
import { ContentMeta } from "../src/models/ContentMeta";
import { SystemConfig } from "../src/models/SystemConfig";
import { xtreamCache } from "../src/services/xtreamCache";
import { Genre } from "../src/models/Genre";
import { hideTitle, enrichLocalTitle, enrichMovies, purgeWas, AskState } from "../src/content/metaEnrichment";
import { customArtPath, customFile, keptTitleKey } from "../src/content/customArt";

const fail404 = () => { const e: any = new Error("404"); e.response = { status: 404 }; return e; };
const detail = (id: number) => ({
  id, title: `Quixel ${id}`, release_date: "2001-05-05", genres: [{ id: 18, name: "Drama" }], production_countries: [], original_language: "en",
  overview: "x", poster_path: `/p${id}.jpg`, backdrop_path: null, vote_average: 7, vote_count: 100, imdb_id: null,
  credits: { cast: [], crew: [] }, keywords: { keywords: [] }, external_ids: { imdb_id: null }, videos: { results: [] },
  images: { logos: [], backdrops: [], posters: [] }, release_dates: { results: [] },
});
let found = true, searched = 0, down = false;
async function standIn(url: string) {
  if (down) throw new Error("ECONNRESET");
  if (/\/search\/movie/.test(url)) { searched++; } 
  if (/\/search\/movie/.test(url)) return { data: { results: found ? [{ id: 700, title: decodeURIComponent(/query=([^&]*)/.exec(url)![1]), release_date: "2001-05-05", popularity: 50 }] : [] } };
  const d = /\/movie\/(\d+)\?/.exec(url);
  if (d && found) return { data: detail(+d[1]) };
  throw fail404();
}
const row = async (id: string) => (await ContentMeta.findByPk(id, { raw: true })) as any;
const base = { type: "movie", portalCategoryId: "5", year: "2001", enrichedAt: new Date(1_700_000_000_000) };

test("a title matched to none loses the old TMDB id", async () => {
  (axios as any).get = standIn;
  await initDB();
  await loadSettings();
  await saveSetting("tmdbToken", "stand-in");
  found = false;
  await ContentMeta.upsert({ id: "local_keep_1", name: "Quixel Gone", ...base, portalCategoryId: "local", tmdbId: 55, source: "tmdb" } as any);
  await enrichLocalTitle({ contentId: "local_keep_1", type: "movie", name: "Quixel Gone", year: null });
  assert.equal((await row("local_keep_1")).tmdbId, null);
});

test("hiding a title keeps the admin's locks aside and the next enrichment gives them back", async () => {
  found = true;
  await Genre.create({ id: "movie_5", title: "Drama", type: "movie", profileId: 1 } as any);
  const lock = { poster: "poster.png", v: 3 };
  await ContentMeta.upsert({ id: "movie_900", name: "Quixel Kept", ...base, poster: "local-art:cmovie_900:poster:3", artLocked: lock, tmdbIdLocked: 9, groupKey: "movie:k" } as any);
  await ContentMeta.upsert({ id: "movie_901", name: "Quixel Kept", ...base, poster: "local-art:cmovie_900:poster:3", artLocked: { poster: "@movie_900", v: 3 }, groupKey: "movie:k" } as any);
  await ContentMeta.upsert({ id: "movie_902", name: "Quixel Plain", ...base, groupKey: "movie:p" } as any);
  await hideTitle("movie_902");
  assert.equal(await SystemConfig.findByPk(keptTitleKey("movie_902")), null, "no lock, nothing kept");
  await hideTitle("movie_900");
  assert.equal(await row("movie_900"), null);
  const kept: any = (await SystemConfig.findByPk(keptTitleKey("movie_900")))!.value;
  assert.deepEqual(Object.keys(kept).sort(), ["artLocked", "backdrop", "backdropHd", "logo", "poster", "tmdbIdLocked"]);
  assert.equal(kept.tmdbIdLocked, 9);
  assert.deepEqual(kept.artLocked, lock);
  assert.equal(kept.poster, "local-art:cmovie_900:poster:3");
  // The other version still reaches the picture through "@movie_900".
  fs.mkdirSync(path.dirname(customFile("movie_900", "poster.png")), { recursive: true });
  fs.writeFileSync(customFile("movie_900", "poster.png"), "x");
  assert.equal(await customArtPath("movie_901", "poster"), customFile("movie_900", "poster.png"));
  // The title comes back with the next enrichment: locks and pin are on the row, the entry is gone.
  await xtreamCache.set("vod_streams_5", [{ stream_id: 900, name: "Quixel Kept", genres_str: "Drama" }]);
  await enrichMovies(new AskState("t"));
  const back = await row("movie_900");
  assert.equal(Number(back.tmdbIdLocked), 9);
  assert.equal(JSON.parse(typeof back.artLocked === "string" ? back.artLocked : JSON.stringify(back.artLocked)).poster, "poster.png");
  assert.equal(back.poster, "local-art:cmovie_900:poster:3", "TMDB's poster does not replace the locked one");
  assert.equal(await SystemConfig.findByPk(keptTitleKey("movie_900")), null);
});

test("after a hide the version shown follows My Library first, then the smaller id on equal times", async () => {
  const mk = (id: string, extra: Record<string, unknown>) => ContentMeta.upsert({ id, name: "Quixel Group", ...base, ...extra } as any);
  await mk("movie_910", { groupKey: "movie:g1", isRepresentative: true, source: "provider", poster: "a" });
  await mk("movie_911", { groupKey: "movie:g1", source: "provider", poster: "b" });
  await mk("local_912", { groupKey: "movie:g1", source: "provider", portalCategoryId: "local" });
  await hideTitle("movie_910");
  assert.equal((await row("local_912")).isRepresentative, 1, "My Library (2) before a poster (1)");
  await mk("movie_921", { groupKey: "movie:g2", source: "provider", poster: "a" });
  await mk("movie_920", { groupKey: "movie:g2", source: "provider", poster: "a" });
  await mk("movie_923", { groupKey: "movie:g2", isRepresentative: true, source: "provider", poster: "a" });
  await hideTitle("movie_923");
  assert.equal((await row("movie_920")).isRepresentative, 1);
  assert.ok(!(await row("movie_921")).isRepresentative);
});

test("a hidden title that comes back with a pin is looked up by the pin, never by name; no answer stores it open with the pin", async () => {
  found = true;
  await ContentMeta.upsert({ id: "movie_930", name: "Quixel Pinned", ...base, tmdbId: 333, tmdbIdLocked: 333, source: "tmdb" } as any);
  await hideTitle("movie_930");
  assert.equal(Number((await SystemConfig.findByPk(keptTitleKey("movie_930")))!.value.tmdbIdLocked), 333);
  // It is listed again under a name a search would answer with another film (id 700).
  await xtreamCache.set("vod_streams_5", [{ stream_id: 930, name: "Quixel Other Film", genres_str: "Drama" }]);
  searched = 0;
  down = true;
  await enrichMovies(new AskState("t"));
  down = false;
  assert.equal(searched, 0, "not searched by name");
  let back: any = await row("movie_930");
  assert.equal(back.enrichedAt, null, "open");
  assert.equal(Number(back.tmdbIdLocked), 333, "the pin is back");
  assert.equal(await SystemConfig.findByPk(keptTitleKey("movie_930")), null);
  // TMDB answers: the pinned id, not the film the name finds.
  await enrichMovies(new AskState("t2"));
  back = await row("movie_930");
  assert.equal(searched, 0);
  assert.equal(Number(back.tmdbId), 333);
  assert.ok(back.enrichedAt);
});

test("another film under the id of one that went is looked up anew, the same one is not, and the admin's match stays", async () => {
  found = true;
  const comesBackAs = async (id: number, was: Record<string, unknown>, now: Record<string, unknown>) => {
    await ContentMeta.upsert({ id: `movie_${id}`, ...base, tmdbId: 444, source: "tmdb", ...was } as any);
    await xtreamCache.set(`tmdb_movie_${id}`, { tmdbId: 444, poster: null, genres: [], countries: [], keywordIds: [], releaseYear: "2001", originalLanguage: "en", rating: null, imdbId: null, details: null });
    await hideTitle(`movie_${id}`);
    await xtreamCache.set("vod_streams_5", [{ stream_id: id, genres_str: "Drama", ...now }]);
    searched = 0;
    await enrichMovies(new AskState("t"));
    assert.equal(await SystemConfig.findByPk(`title_was:movie_${id}`), null);
    return [Number((await row(`movie_${id}`)).tmdbId), searched > 0];
  };
  assert.deepEqual(await comesBackAs(940, { name: "Quixel Old" }, { name: "Quixel Old 4K", year: "2002" }), [444, false]);
  assert.deepEqual(await comesBackAs(941, { name: "Quixel Old" }, { name: "Quixel New" }), [700, true]);
  assert.deepEqual(await comesBackAs(942, { name: "Quixel Old", year: "1975" }, { name: "Quixel Old", year: "2001" }), [700, true]);
  assert.deepEqual(await comesBackAs(943, { name: "Quixel Old", tmdbIdLocked: 444 }, { name: "Quixel New" }), [444, false]);
});

test("while TMDB is away only a film of the same name keeps the old details, open until there is an answer", async () => {
  found = true;
  for (const [id, was, isKept] of [[950, "Quixel Twin", true], [951, "Quixel Other", false]] as const) {
    await ContentMeta.upsert({ id: `movie_${id}`, ...base, name: was, year: "1975", tmdbId: 444, source: "tmdb" } as any);
    await xtreamCache.set(`tmdb_movie_${id}`, { tmdbId: 444, overview: "Old.", poster: null, genres: [], countries: [], keywordIds: [], releaseYear: "1975", originalLanguage: "en", rating: null, imdbId: null, details: null });
    await hideTitle(`movie_${id}`);
    await xtreamCache.set("vod_streams_5", [{ stream_id: id, name: "Quixel Twin", year: "2001", genres_str: "Drama" }]);
    down = true;
    for (let day = 0; day < 2; day++) {
      await enrichMovies(new AskState("t"));
      const open = await row(`movie_${id}`);
      assert.deepEqual([open.tmdbId, open.overview, open.enrichedAt], isKept ? [444, "Old.", null] : [null, null, null], was);
      assert.equal(!!(await SystemConfig.findByPk(`title_was:movie_${id}`)), isKept);
    }
    down = false;
    await enrichMovies(new AskState("t"));
    assert.equal(Number((await row(`movie_${id}`)).tmdbId), 700, was);
    assert.equal(await SystemConfig.findByPk(`title_was:movie_${id}`), null);
  }
});

test("a note of what a title was called goes with what is kept for its id, or after a year", async () => {
  for (const key of ["title_was:movie_1", "title_was:series_1", "title_was:movie_2", "title_was:movie_3", "kept_title:movie_3"]) await SystemConfig.upsert({ key, value: {} } as any);
  for (const key of ["tmdb_movie_1", "tmdb_tv_1", "tmdb_tv_2"]) await xtreamCache.set(key, { _not_found: true });
  const left = async () => ((await SystemConfig.findAll({ raw: true })) as any[]).map((r) => r.key).filter((key) => /_was:|movie_3$/.test(key)).sort();
  await purgeWas();
  assert.deepEqual(await left(), ["kept_title:movie_3", "title_was:movie_1", "title_was:movie_3", "title_was:series_1"]);
  await purgeWas(Date.now() + 366 * 24 * 60 * 60 * 1000);
  assert.deepEqual(await left(), ["kept_title:movie_3"]);
});
