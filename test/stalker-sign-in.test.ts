// Signing in to a Stalker portal, and what is asked after a refusal (providers/stalker.ts,
// signInBrake.ts): a portal that refuses must not be asked for one session after another. The portal is
// in this process (axios's adapter), and time is moved by hand.
import { test, beforeEach, after } from "node:test";
import assert from "node:assert/strict";
import fs from "fs";
import os from "os";
import path from "path";
import { AxiosError } from "axios";

process.env.SQLITE_DB_PATH = fs.mkdtempSync(path.join(os.tmpdir(), "pc-stalker-sign-in-"));
process.env.LOG_LEVEL = "fatal";
process.env.API_RETRIES = "0";
const { initialConfig } = require("../src/config/server") as typeof import("../src/config/server");
const { httpClient } = require("../src/streaming/httpClient") as typeof import("../src/streaming/httpClient");
const { addressAlone, fieldsOf, StalkerAPI, stalkerApi } = require("../src/providers/stalker") as typeof import("../src/providers/stalker");
const { cmdPlayerV2 } = require("../src/streaming/cmdPlayer") as typeof import("../src/streaming/cmdPlayer");
const { inBackground, resetPortalPaceForTests } = require("../src/services/portalPace") as typeof import("../src/services/portalPace");
const { isProviderDown } = require("../src/streaming/providerDown") as typeof import("../src/streaming/providerDown");

type Reply = { status?: number; body?: unknown; retry?: string; code?: string; after?: Promise<void> };
let portal: (action: string, token: string, mac: string) => Reply | undefined = () => undefined;
let asked: string[] = [];
let shift = 0;
const realNow = Date.now, realElapsed = performance.now.bind(performance), realAdapter = httpClient.defaults.adapter;
Date.now = () => realNow() + shift;
performance.now = () => realElapsed() + shift;
after(() => { Date.now = realNow; performance.now = realElapsed; httpClient.defaults.adapter = realAdapter; });

httpClient.defaults.adapter = (async (config: any) => {
  const { action } = config.params;
  const token = String(config.headers.get("Authorization")).replace(/^Bearer ?/, "");
  asked.push(action);
  const usual: Reply = action === "handshake" ? { body: { js: { token: "always the same" } } } : action === "get_profile" ? { body: { js: { id: 1 } } } : { body: { js: { cmd: "ffmpeg http://cdn.invalid/1.ts" } } };
  const mac = String(config.headers.get("Cookie")).match(/mac=([^;]+)/)?.[1] ?? "";
  const { status = 200, body = "", retry, code, after } = portal(action, token, mac) ?? usual;
  await Promise.race([after, new Promise((_, stop) => config.signal?.addEventListener("abort", () => stop(new AxiosError("canceled", "ERR_CANCELED", config, {}))))]);
  if (code) throw new AxiosError(`connect ${code}`, code, config, {});
  const response: any = { status, statusText: "", headers: retry ? { "retry-after": retry } : {}, config, request: {}, data: typeof body === "string" ? body : JSON.stringify(body) };
  if (!config.validateStatus(status)) throw new AxiosError(`Request failed with status code ${status}`, "ERR_BAD_REQUEST", config, {}, response);
  return response;
}) as any;

let api: InstanceType<typeof StalkerAPI>;
const count = (action: string) => asked.filter((a) => a === action).length;
const link = (id: number) => api.getMovieLink({ series: "0", id, download: 0 });
const fails = (work: Promise<unknown>) => work.then(() => assert.fail("it answered"), (err) => err);
const MIN = 60_000;

beforeEach(async () => {
  Object.assign(initialConfig, { hostname: "portal.invalid", port: 80, contextPath: "", mac: "right", providerType: "stalker" });
  portal = () => undefined;
  asked = [];
  resetPortalPaceForTests();
  api = new StalkerAPI();
  await (api as any).loading; // there is no database here: no stored token
});

test("a blocked account is asked once, not by every request", async () => {
  portal = (action) => (action === "get_profile" ? { body: { js: { id: 1, blocked: "1" } } } : undefined);
  for (let i = 0; i < 20; i++) await fails(inBackground(() => api.getEPG(String(i))));
  assert.deepEqual(asked, ["handshake", "get_profile"]);
  shift += 29 * MIN;
  await fails(link(1));
  assert.equal(count("handshake"), 1);
  shift += 2 * MIN;
  await fails(link(1));
  assert.equal(count("handshake"), 2);
});

test("after a failed sign-in the wait doubles, and a success ends it", async () => {
  let refuses = true;
  portal = (action) => (action === "handshake" && refuses ? { body: { js: [] } } : undefined);
  const triesAfter = async (ms: number) => { shift += ms; asked = []; await link(1).catch(() => undefined); return count("handshake"); };
  assert.equal(await triesAfter(0), 1);
  assert.equal(await triesAfter(29_000), 0);
  assert.equal(await triesAfter(2_000), 1);
  assert.equal(await triesAfter(31_000), 0);
  assert.equal(await triesAfter(30_000), 1);
  refuses = false;
  assert.equal(await triesAfter(121_000), 1);
  assert.equal(count("create_link"), 1);
});

test("an admin's new token and a cleared cache end the wait", async () => {
  portal = (action) => (action === "handshake" ? { status: 403 } : undefined);
  await fails(link(1));
  await api.fetchNewToken();
  assert.equal(count("handshake"), 2);
  api.clearCache();
  portal = () => undefined;
  await link(1);
  assert.equal(count("handshake"), 3);
});

test("a portal that does not answer is still said to be down, and tried every two minutes at least", async () => {
  portal = (action) => (action === "handshake" ? { code: "ETIMEDOUT" } : undefined);
  for (let i = 0; i < 6; i++) { await fails(link(1)); shift += 121_000; }
  assert.equal(count("handshake"), 6);
  await fails(link(1));
  const paused = await fails(link(2));
  assert.equal(isProviderDown(paused), true);
});

test("an hour away, then 502 while it starts, then back: playing within two minutes", async () => {
  await link(1);
  let answer: Reply | undefined = { code: "ETIMEDOUT" };
  portal = () => answer;
  const seconds = async (n: number, each = 20) => { for (let t = 0; t < n; t += each) { shift += each * 1000; const err = await link(t).then(() => null, (e) => e); if (!err) return t + each; assert.equal(isProviderDown(err), true, err.message); } return Infinity; };
  assert.equal(await seconds(3700), Infinity);
  answer = { status: 502 };
  assert.equal(await seconds(60), Infinity);
  answer = { body: "<html>Maintenance</html>" };
  portal = (action) => (action === "create_link" ? { status: 503 } : answer);
  assert.equal(await seconds(60), Infinity);
  portal = () => undefined;
  const waited = await seconds(300);
  assert.ok(waited <= 140, `${waited} s`);
});

test("a wrong MAC corrected while the handshake is under way: the next request signs in with the new one", async () => {
  initialConfig.mac = "wrong";
  let answer = () => {};
  const held = new Promise<void>((r) => (answer = r));
  const macs: string[] = [];
  portal = (action, _token, mac) => {
    if (action === "handshake") macs.push(mac);
    return action === "handshake" && mac === "wrong" ? { status: 403, after: held } : undefined;
  };
  const before = link(1);
  await new Promise((r) => setImmediate(r));
  initialConfig.mac = "right";
  api.clearCache();
  answer();
  await Promise.all([before, link(2)]);
  assert.deepEqual(macs, ["wrong", "right"]);
  await link(3);
  assert.equal(count("handshake"), 2);
});

test("the session before is kept when the portal goes away while a new one is made", async () => {
  await link(1);
  shift += 6 * MIN;
  portal = (action, token) => (action === "handshake" ? { status: 502 } : action === "create_link" && token ? { status: 403 } : undefined);
  assert.equal(isProviderDown(await fails(link(2))), true);
  portal = (action) => (action === "handshake" ? { status: 502 } : undefined);
  asked = [];
  await link(3);
  assert.deepEqual(asked, ["create_link"]);
});

test("an hour without use: the session there was is renewed, without a handshake", async () => {
  await link(1);
  shift += 61 * MIN;
  asked = [];
  await inBackground(() => api.getEPG("1"));
  assert.deepEqual(asked, ["get_profile", "get_all_program_for_ch"]);
});

test("an hour without use, and the portal has forgotten the session: then a handshake", async () => {
  await link(1);
  shift += 61 * MIN;
  asked = [];
  let forgot = true;
  portal = (action) => { if (action === "handshake") forgot = false; return action === "get_profile" && forgot ? { body: "Authorization failed." } : undefined; };
  await link(2);
  assert.deepEqual(asked, ["get_profile", "handshake", "get_profile", "create_link"]);
});

test("an hour without use, and the portal is away: no handshake, and nothing is asked with the old token", async () => {
  await link(1);
  shift += 61 * MIN;
  asked = [];
  portal = () => ({ status: 502 });
  assert.equal(isProviderDown(await fails(link(2))), true);
  assert.equal(isProviderDown(await fails(link(3))), true);
  assert.deepEqual(asked, ["get_profile"]);
  portal = () => undefined;
  shift += 31_000;
  await link(2);
  assert.deepEqual(asked, ["get_profile", "get_profile", "create_link"]);
});

test("a handshake without a token, twice, then with one", async () => {
  portal = (action) => (action === "handshake" && count("handshake") <= 2 ? { body: { js: { msg: "no" }, text: "query counter: 1" } } : undefined);
  await fails(link(1));
  await fails(link(2));
  shift += 31_000;
  await fails(link(1));
  shift += 61_000;
  await link(1);
  assert.deepEqual(asked, ["handshake", "handshake", "handshake", "get_profile", "create_link"]);
});

test("an admin's new token, but the handshake gives none: the session there was goes on", async () => {
  await link(1);
  asked = [];
  portal = (action) => (action === "handshake" ? { body: { js: [] } } : undefined);
  assert.equal((await api.fetchNewToken()).token, "always the same");
  assert.deepEqual(asked, ["handshake", "get_profile"]);
  await link(2);
  assert.equal(count("handshake"), 1);
});

test("of an answer only the names of its fields are logged", () => {
  assert.equal(fieldsOf({ js: { random: "secret-r", "not valid": 1 }, text: "secret-t" }), "{js, text}, js: {random, not?valid}");
  assert.equal(fieldsOf({ js: [] }), "{js}, js: a list of 0");
  assert.equal(fieldsOf({ js: null }), "{js}, js: null");
});

test("a clock that is set back changes nothing", async () => {
  portal = (action) => (action === "handshake" ? { status: 403 } : undefined);
  await fails(link(1));
  const now = Date.now;
  Date.now = () => realNow() + shift - 24 * 60 * MIN;
  try {
    portal = () => undefined;
    // 31 s pass by the other clock.
    const elapsed = performance.now;
    performance.now = () => elapsed() + 31_000;
    try { await link(1); } finally { performance.now = elapsed; }
  } finally { Date.now = now; }
  assert.equal(count("create_link"), 1);
});

test("a profile call that did not get through is made again with the same token", async () => {
  let isUp = false;
  portal = (action) => (action === "get_profile" && !isUp ? { status: 503 } : undefined);
  await fails(link(1));
  isUp = true;
  shift += 31_000;
  await link(1);
  assert.deepEqual(asked, ["handshake", "get_profile", "get_profile", "create_link"]);
});

test("a question that is always refused does not sign in each time", async () => {
  portal = (action) => (action === "create_link" ? { status: 403 } : undefined);
  await fails(link(1));
  assert.deepEqual(asked, ["handshake", "get_profile", "create_link"]);
  for (let i = 2; i < 12; i++) await fails(link(i));
  assert.equal(count("handshake"), 1);
  assert.equal(count("create_link"), 11);
  // Nor does it keep others from the portal.
  portal = () => undefined;
  await link(1);
  // An older session may be the reason.
  shift += 6 * MIN;
  portal = (action) => (action === "create_link" ? { body: "Authorization failed." } : undefined);
  await fails(link(1));
  assert.equal(count("handshake"), 2);
});

test("a session another device took: the second question signs in, and plays", async () => {
  await link(1);
  shift += 60_000;
  asked = [];
  let taken = true;
  portal = (action) => { if (action === "handshake") taken = false; return action === "create_link" && taken ? { status: 403 } : undefined; };
  await fails(link(1));
  await fails(link(1));
  assert.equal(count("handshake"), 0);
  await link(2);
  assert.equal(count("handshake"), 1);
  await link(1);
  assert.deepEqual(asked, ["create_link", "create_link", "create_link", "handshake", "get_profile", "create_link", "create_link"]);
});

test("two devices that fight over the session: one sign-in in 30 s at most", async () => {
  await link(1);
  asked = [];
  // The other one takes it back 5 s after each of our sign-ins.
  let ours = Date.now();
  portal = (action) => { if (action === "handshake") ours = Date.now(); return action === "create_link" && Date.now() - ours >= 5000 ? { status: 403 } : undefined; };
  for (let second = 0; second < 300; second++) { shift += 1000; await link(second).catch(() => undefined); }
  assert.ok(count("handshake") >= 5 && count("handshake") <= 10, `${count("handshake")} in 300 s`);
});

test("several forbidden channels in a row look like that: the wait doubles, for signing in does not help", async () => {
  await link(1);
  asked = [];
  portal = (action) => (action === "create_link" ? { status: 403 } : undefined);
  for (let second = 0; second < 1800; second++) { shift += 1000; await link(second).catch(() => undefined); }
  assert.ok(count("handshake") <= 7, `${count("handshake")} in half an hour`);
});

test("a refusal after another request has signed in uses that session, though its token reads the same", async () => {
  await link(1);
  shift += 6 * MIN;
  asked = [];
  let refusals = 0;
  portal = (action) => (action === "create_link" && refusals++ < 3 ? { status: 401 } : undefined);
  await Promise.all([link(1), link(2), link(3)]);
  assert.equal(count("handshake"), 1);
  assert.equal(count("create_link"), 6);
});

test("a live link: once more after a 5xx, not after a refusal", async () => {
  const real = stalkerApi.getChannelLink;
  let calls = 0;
  const failing = (error: object) => { calls = 0; (stalkerApi as any).getChannelLink = async () => { calls++; throw Object.assign(new Error("no"), error); }; };
  try {
    failing({ portalStatus: 502 });
    assert.equal(await cmdPlayerV2("ffrt http://localhost/ch/3_"), null);
    assert.equal(calls, 2);
    for (const error of [{ portalStatus: 403 }, { portalStatus: 502, signInFailed: true }, { signInPaused: true }, { notSent: true }]) {
      failing(error);
      assert.equal(await cmdPlayerV2("ffrt http://localhost/ch/4_"), null);
      assert.equal(calls, 1, JSON.stringify(error));
    }
  } finally {
    (stalkerApi as any).getChannelLink = real;
  }
});

test("a live link is asked for again only when the answer held none", async () => {
  const real = stalkerApi.getChannelLink;
  let calls = 0;
  try {
    (stalkerApi as any).getChannelLink = async () => { calls++; throw new Error("refused"); };
    assert.equal(await cmdPlayerV2("ffrt http://localhost/ch/1_"), null);
    assert.equal(calls, 1);
    calls = 0;
    (stalkerApi as any).getChannelLink = async () => ({ js: { cmd: ++calls < 2 ? "" : "http://cdn.invalid/1.ts" } });
    assert.equal(await cmdPlayerV2("ffrt http://localhost/ch/2_"), "http://cdn.invalid/1.ts");
    assert.equal(calls, 2);
  } finally {
    (stalkerApi as any).getChannelLink = real;
  }
});

test("a request that waited for its turn does not go out when the breaker opened meanwhile", async () => {
  await link(1);
  asked = [];
  portal = (action) => (action === "create_link" ? { status: 500 } : undefined);
  const results = await Promise.all(Array.from({ length: 12 }, (_, i) => fails(link(100 + i))));
  const stopped = results.filter((err) => /breaker is open/.test(err.message)).length;
  assert.ok(stopped > 0, "some had to wait, and were not sent");
  assert.equal(count("create_link") + stopped, 12);
});

test("a dead session answered with a page: after three renewals a handshake; not when nobody answers", async () => {
  await link(1);
  shift += 61 * MIN;
  asked = [];
  let old = true;
  portal = (action) => (action === "handshake" ? (old = false, undefined) : action === "get_profile" && old ? { body: "<html>" } : undefined);
  for (let i = 0; i < 3; i++) { await fails(link(1)); shift += 3 * MIN; }
  assert.deepEqual(asked, ["get_profile", "get_profile", "get_profile"]);
  await link(1);
  assert.deepEqual(asked.slice(3), ["handshake", "get_profile", "create_link"]);

  shift += 61 * MIN;
  asked = [];
  portal = () => ({ code: "ECONNREFUSED" });
  for (let i = 0; i < 6; i++) { await fails(link(1)); shift += 3 * MIN; }
  assert.equal(count("handshake"), 0);
  portal = () => undefined;
  await link(1);
  assert.equal(count("handshake"), 0, "the session of before goes on");
});

test("a forbidden channel in an older session, and a handshake without a token: the others play on", async () => {
  await link(1);
  shift += 6 * MIN;
  asked = [];
  portal = (action) => (action === "handshake" ? { body: { js: [] } } : action === "create_link" ? { status: 403 } : undefined);
  await fails(link(2));
  assert.deepEqual(asked, ["create_link", "handshake", "get_profile", "create_link"]);
  portal = (action) => (action === "handshake" ? { body: { js: [] } } : undefined);
  await link(3);
  assert.equal(count("handshake"), 1);
});

test("a dead session, and a handshake without a token: nobody plays, and the portal is asked once", async () => {
  await link(1);
  shift += 6 * MIN;
  asked = [];
  portal = (action) => (action === "handshake" ? { body: { js: [] } } : { body: "Authorization failed." });
  await fails(link(2));
  await fails(link(3));
  assert.deepEqual(asked, ["create_link", "handshake", "get_profile"]);
});

test("a dead session answered with a page near the end of its hour too: given up all the same", async () => {
  await link(1);
  shift += 56 * MIN;
  let old = true;
  portal = (action) => (action === "handshake" ? (old = false, undefined) : action === "get_profile" && old ? { status: 404 } : undefined);
  await api.getToken(false); // renewed early: it still holds
  shift += 5 * MIN;
  asked = [];
  for (let i = 0; i < 3; i++) { await fails(link(1)); shift += 3 * MIN; }
  await link(1);
  assert.deepEqual(asked, ["get_profile", "get_profile", "get_profile", "handshake", "get_profile", "create_link"]);
});

test("a link is its address alone, without the player some portals put before it", async () => {
  for (const [cmd, want] of [
    ["http://cdn.invalid/1.mkv?a=b c", "http://cdn.invalid/1.mkv?a=b c"], ["ffmpeg http://cdn.invalid/1.mkv", "http://cdn.invalid/1.mkv"], [" ffrt3\thttps://cdn.invalid/1", "https://cdn.invalid/1"], ["Auto HTTP://cdn.invalid/1", "HTTP://cdn.invalid/1"],
    ["ffrt http://localhost/ch/71_", "ffrt http://localhost/ch/71_"], ["ffrt http://localhosts.invalid/1", "http://localhosts.invalid/1"], ["ffmpeg /media/1.mpg", "ffmpeg /media/1.mpg"], ["/media/1.mpg", "/media/1.mpg"], ["two words http://cdn.invalid/1", "two words http://cdn.invalid/1"], ["", ""],
  ]) assert.equal(addressAlone(cmd), want, cmd);
  const film = await link(1);
  assert.equal((film as any).js.cmd, "http://cdn.invalid/1.ts");
  assert.equal((await api.getChannelLink("ffrt http://localhost/ch/71_") as any).js.cmd, "http://cdn.invalid/1.ts");
});
