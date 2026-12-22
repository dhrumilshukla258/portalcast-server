// What the front door says of the titles it opens (infra/titleCalls.ts): only it may, a title goes only
// while the portal answers, and a detail answer it kept is not written over.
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
const { ContentCache } = require("../src/models/ContentCache") as typeof import("../src/models/ContentCache");

const server = Hapi.server();
const removed: unknown[][] = [];
let answers = true;
let fails = false;

before(() => {
  registerTitleCalls(server, async (...args) => { if (fails) throw new Error("busy"); removed.push(args); }, () => answers);
});
beforeEach(() => { removed.length = 0; answers = true; fails = false; });

const call = async (payload: object, token: string | null = TOKEN) => {
  const res = await server.inject({ method: "POST", url: "/__front/title-gone", payload, headers: token ? { "x-portalcast-call": token } : {} });
  return { status: res.statusCode, body: JSON.parse(res.payload) };
};

test("a title the portal has no more is removed, with its category", async () => {
  assert.deepEqual(await call({ id: "movie_5", category: "10" }), { status: 200, body: { ok: true } });
  assert.deepEqual(await call({ id: "series_281474976710857", category: "*" }), { status: 200, body: { ok: true } });
  assert.deepEqual(removed, [["movie_5", "10"], ["series_281474976710857", "*"]]);
  fails = true;
  assert.deepEqual((await call({ id: "movie_5", category: "10" })).body, { ok: false });
});

test("nothing is removed while the portal does not answer", async () => {
  answers = false;
  assert.deepEqual(await call({ id: "movie_5", category: "10" }), { status: 200, body: { ok: false } });
  assert.deepEqual(removed, []);
});

test("what is no title is refused, and so is everybody else", async () => {
  for (const body of [{}, { id: "movie_5" }, { id: 5, category: "1" }, { id: "movie_L5", category: "1" }, { id: "movie_0", category: "1" }, { id: "episode_5", category: "1" }, { id: "movie_5", category: 1 }]) {
    assert.equal((await call(body)).status, 400, JSON.stringify(body));
  }
  for (const token of [null, "b".repeat(64)]) assert.equal((await call({ id: "movie_5", category: "1" }, token)).status, 404);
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
