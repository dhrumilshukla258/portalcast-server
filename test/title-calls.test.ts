// What the front door says of the titles it opens (infra/titleCalls.ts): only it may, a title is hidden only
// for the profile whose provider gave an empty list, and a detail answer it kept is not written over.
import { test, before, beforeEach } from "node:test";
import assert from "node:assert/strict";
import crypto from "crypto";
import fs from "fs";
import os from "os";
import path from "path";
import Hapi from "@hapi/hapi";

const TOKEN = crypto.randomBytes(32).toString("hex");
process.env.PORTALCAST_FRONT_TOKEN = TOKEN;
process.env.SQLITE_DB_PATH = fs.mkdtempSync(path.join(os.tmpdir(), "pc-title-calls-"));
process.env.LOG_LEVEL = "fatal";
// Required after the token is set: the module reads it once when it loads.
require("../src/db/index");
const { registerTitleCalls, keptByFrontDoor } = require("../src/infra/titleCalls") as typeof import("../src/infra/titleCalls");
const { setActiveSlot } = require("../src/config/profileSlots") as typeof import("../src/config/profileSlots");
const { ContentCache } = require("../src/models/ContentCache") as typeof import("../src/models/ContentCache");

const server = Hapi.server();
const removed: unknown[][] = [];
let slot = 0;
let fails = false;

before(() => {
  registerTitleCalls(server, async (...args) => { if (fails) throw new Error("busy"); removed.push(args); }, () => slot);
});
beforeEach(() => { removed.length = 0; slot = 0; setActiveSlot(0); fails = false; });

const call = async (payload: object, token: string | null = TOKEN) => {
  const res = await server.inject({ method: "POST", url: "/__front/title-gone", payload, headers: token ? { "x-portalcast-call": token } : {} });
  return { status: res.statusCode, body: JSON.parse(res.payload) };
};

const gone = (id: unknown, category: unknown = "10", more: object = {}) => ({ id, category, slot: 0, titles: 0, ...more });
const SECOND = "series_281474976710857"; // of the profile in range 1

test("a title the provider has no more is hidden, with its category", async () => {
  assert.deepEqual(await call(gone("movie_5")), { status: 200, body: { ok: true } });
  assert.deepEqual(removed, [["movie_5", "10"]]);
  fails = true;
  assert.deepEqual((await call(gone("movie_5"))).body, { ok: false });
});

test("nothing of another profile is touched", async () => {
  assert.deepEqual((await call(gone(SECOND, "*"))).body, { ok: false }, "its id");
  assert.deepEqual((await call(gone("movie_5", "10", { slot: 1 }))).body, { ok: false }, "its answer");
  slot = 1;
  assert.deepEqual((await call(gone("movie_5"))).body, { ok: false }, "the provider is another one already");
  setActiveSlot(1);
  assert.deepEqual((await call(gone("movie_5"))).body, { ok: false }, "switched meanwhile");
  assert.deepEqual(removed, []);
  assert.deepEqual((await call(gone(SECOND, "*", { slot: 1 }))).body, { ok: true });
  assert.deepEqual(removed, [[SECOND, "*"]]);
});

test("what is no empty list for a title is refused, and so is everybody else", async () => {
  for (const body of [{}, { id: "movie_5", category: "1" }, gone(5), gone("movie_L5"), gone("movie_0"), gone("episode_5"), gone("movie_5", 1), gone("movie_5", "1", { titles: 1 }), gone("movie_5", "1", { titles: undefined }), gone("movie_5", "1", { slot: "0" })]) {
    assert.equal((await call(body)).status, 400, JSON.stringify(body));
  }
  for (const token of [null, "b".repeat(64)]) assert.equal((await call(gone("movie_5"), token)).status, 404);
  assert.deepEqual(removed, []);
});

test("an answer the front door kept counts until it runs out, for its profile", async () => {
  await (ContentCache as any).sync();
  const row = (cacheKey: string, ms: number) => ContentCache.create({ cacheKey, profileId: 1, response: {}, expiresAt: new Date(Date.now() + ms) } as any);
  await row("movie-detail-v2:5:0:1", 60_000);
  await row("movie-detail-v2:6:0:1", -60_000);
  assert.equal(await keptByFrontDoor(1, "movie-detail-v2:5:0:1"), true);
  assert.equal(await keptByFrontDoor(2, "movie-detail-v2:5:0:1"), false);
  assert.equal(await keptByFrontDoor(1, "movie-detail-v2:6:0:1"), false);
  assert.equal(await keptByFrontDoor(1, null), false);
});
