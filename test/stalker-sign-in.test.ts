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
const { StalkerAPI, stalkerApi } = require("../src/providers/stalker") as typeof import("../src/providers/stalker");
const { cmdPlayerV2 } = require("../src/streaming/cmdPlayer") as typeof import("../src/streaming/cmdPlayer");
const { inBackground, resetPortalPaceForTests } = require("../src/services/portalPace") as typeof import("../src/services/portalPace");
const { isProviderDown } = require("../src/streaming/providerDown") as typeof import("../src/streaming/providerDown");

type Reply = { status?: number; body?: unknown; retry?: string; code?: string };
let portal: (action: string, token: string) => Reply | undefined = () => undefined;
let asked: string[] = [];
let shift = 0;
const realNow = Date.now, realAdapter = httpClient.defaults.adapter;
Date.now = () => realNow() + shift;
after(() => { Date.now = realNow; httpClient.defaults.adapter = realAdapter; });

httpClient.defaults.adapter = (async (config: any) => {
  const { action } = config.params;
  const token = String(config.headers.get("Authorization")).replace(/^Bearer ?/, "");
  asked.push(action);
  const usual: Reply = action === "handshake" ? { body: { js: { token: "always the same" } } } : action === "get_profile" ? { body: { js: { id: 1 } } } : { body: { js: { cmd: "ffmpeg http://cdn.invalid/1.ts" } } };
  const { status = 200, body = "", retry, code } = portal(action, token) ?? usual;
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

beforeEach(() => {
  Object.assign(initialConfig, { hostname: "portal.invalid", port: 80, contextPath: "", providerType: "stalker" });
  portal = () => undefined;
  asked = [];
  resetPortalPaceForTests();
  api = new StalkerAPI();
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
