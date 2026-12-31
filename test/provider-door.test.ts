// What the front door asks of the provider (infra/providerDoor.ts): only it may ask, it gets the
// provider's own answer as it is, and no address or account shows in an error or the log.
import { test, before, beforeEach } from "node:test";
import assert from "node:assert/strict";
import crypto from "crypto";
import fs from "fs";
import os from "os";
import path from "path";
import Hapi from "@hapi/hapi";

const TOKEN = crypto.randomBytes(32).toString("hex");
process.env.PORTALCAST_FRONT_TOKEN = TOKEN;
process.env.SQLITE_DB_PATH = fs.mkdtempSync(path.join(os.tmpdir(), "pc-provider-door-"));
// Required after the token is set: the module reads it once when it loads.
const { registerProviderDoor } = require("../src/infra/providerDoor") as typeof import("../src/infra/providerDoor");
const { setLogBroadcaster } = require("../src/infra/logger") as typeof import("../src/infra/logger");
const { scopeProvider, SLOT_SPAN } = require("../src/providers/profileIds") as typeof import("../src/providers/profileIds");

const server = Hapi.server();
const asked: unknown[][] = [];
const logged: string[] = [];
let slot = 0;
let answer: () => unknown = () => ({ js: [] });
const method = (name: string) => async (...args: unknown[]) => { asked.push([name, ...args]); return answer(); };
const provider = Object.fromEntries(["getMovies", "getSeries", "getMovieLink", "getSeriesLink", "getExpiry"].map((name) => [name, method(name)])) as any;

before(() => {
  setLogBroadcaster((_level, message) => { logged.push(message); });
  registerProviderDoor(server, () => scopeProvider(provider, slot), () => slot);
});
beforeEach(() => { asked.length = 0; logged.length = 0; slot = 0; answer = () => ({ js: [] }); });

const call = async (payload: object, token: string | null = TOKEN) => {
  const res = await server.inject({ method: "POST", url: "/__front/provider", payload, headers: token ? { "x-portalcast-call": token } : {} });
  return { status: res.statusCode, text: res.payload };
};

test("each op asks the provider once, with its arguments", async () => {
  await call({ op: "movies", args: { category: "*", page: 1, movieId: "7" } });
  await call({ op: "series", args: { category: "12", page: 2, movieId: 7, seasonId: "7:1" } });
  await call({ op: "movie_link", args: { series: "", id: "7", download: 0 } });
  await call({ op: "series_link", args: { series: 2, id: 7, cmd: "/media/7.mpg" } });
  await call({ op: "movie_link", args: { series: "0", id: "x", cmd: "" } });
  await call({ op: "expiry", args: {} });
  assert.deepEqual(asked, [
    ["getMovies", { category: "*", page: 1, movieId: "7" }],
    ["getSeries", { category: "12", page: 2, movieId: 7, seasonId: "7:1" }],
    ["getMovieLink", { series: "", id: 7, download: 0, cmd: undefined }],
    ["getSeriesLink", { series: 2, id: 7, download: 0, cmd: "/media/7.mpg" }],
    ["getMovieLink", { series: "0", id: NaN, download: 0, cmd: undefined }],
    ["getExpiry"],
  ]);
});

test("a second profile's ids are the portal's own again", async () => {
  slot = 1;
  await call({ op: "movie_link", args: { series: "", id: String(SLOT_SPAN + 7) } });
  assert.equal((asked[0][1] as any).id, 7);
});

test("the answer is the provider's, in its order", async () => {
  answer = () => JSON.parse('{"z":1.50,"js":{"b":1,"2":0,"cmd":"http://cdn.invalid/a?b=\\u00e9"}}');
  assert.deepEqual(await call({ op: "movie_link", args: { id: 7 } }), { status: 200, text: '{"ok":{"z":1.5,"js":{"2":0,"b":1,"cmd":"http://cdn.invalid/a?b=é"}},"slot":0}' });
  for (const [value, text] of [[null, "null"], [undefined, "null"], ["", '""'], [[], "[]"]]) {
    answer = () => value;
    assert.equal((await call({ op: "expiry", args: {} })).text, `{"ok":${text},"slot":0}`);
  }
});

test("requests that share an answer each get it as it came", async () => {
  // As Stalker's create_link does for two at the same moment; the live routes then change theirs.
  const shared = { js: { cmd: "http://cdn.invalid/a" } };
  let give: (value: unknown) => void = () => {};
  const waiting = new Promise((resolve) => { give = resolve; });
  answer = () => waiting;
  const both = [call({ op: "movie_link", args: { id: 7 } }), call({ op: "movie_link", args: { id: 7 } })];
  await new Promise((r) => setTimeout(r, 20));
  give(shared);
  void waiting.then(() => setImmediate(() => { shared.js.cmd = "changed"; }));
  for (const got of await Promise.all(both)) assert.equal(got.text, '{"ok":{"js":{"cmd":"http://cdn.invalid/a"}},"slot":0}');
});

test("how many seasons TMDB lists is unknown without a key", async () => {
  assert.equal((await call({ op: "tmdb_season_count", args: { tmdbId: 7 } })).text, '{"ok":null,"slot":0}');
  assert.deepEqual(asked, [], "the provider is not asked");
});

test("a failure tells the front door only its kind, and the log no account and no path", async () => {
  const address = "http://portal.invalid/player_api.php?username=someone&password=hidden";
  const failing = (more: object) => () => { throw Object.assign(new Error(`GET ${address} failed`), { config: { url: address } }, more); };
  for (const [more, text] of [
    [{ response: { status: 404 } }, '{"failed":404}'],
    [{ response: { status: 429 } }, '{"failed":429}'],
    [{}, '{"failed":null}'],
    [{ code: "ECONNREFUSED" }, '{"down":true}'],
    [{ cause: { code: "ENOTFOUND" } }, '{"down":true}'],
    [{ message: "StalkerAPI circuit breaker is open" }, '{"down":true}'],
  ] as const) {
    answer = failing(more);
    assert.deepEqual(await call({ op: "movie_link", args: { id: 7 } }), { status: 200, text });
  }
  assert.equal(asked.length, 6);
  assert.equal(logged.length, 6);
  assert.ok(logged.every((line) => line.includes("movie_link") && !/someone|hidden|player_api/.test(line)), logged.join("\n"));
  assert.match(logged.at(-1)!, /circuit breaker is open/, "the log says why");
});

test("what is no question is refused, and so is everybody else", async () => {
  for (const body of [{}, { op: "movies" }, { op: "getToken", args: {} }, { op: "constructor", args: {} }, { op: 1, args: {} }, { op: "movies", args: [] }, { op: "movies", args: null }, { op: "movies", args: "x" }]) {
    assert.equal((await call(body)).status, 400, JSON.stringify(body));
  }
  for (const token of [null, crypto.randomBytes(32).toString("hex")]) assert.equal((await call({ op: "expiry", args: {} }, token)).status, 404);
  assert.deepEqual(asked, []);
});
