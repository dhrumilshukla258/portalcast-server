// What the front door asks for a portal's live channels (infra/liveCalls.ts): only it may ask, and
// it gets the link and nothing else.
import { test, before } from "node:test";
import assert from "node:assert/strict";
import fs from "fs";
import os from "os";
import path from "path";
import Hapi from "@hapi/hapi";

const TOKEN = "a".repeat(64);
process.env.PORTALCAST_FRONT_TOKEN = TOKEN;
process.env.SQLITE_DB_PATH = fs.mkdtempSync(path.join(os.tmpdir(), "pc-live-calls-"));
process.env.LOG_LEVEL = "fatal";
// Required after the token is set: the module reads it once when it loads.
const { registerLiveCalls } = require("../src/infra/liveCalls") as typeof import("../src/infra/liveCalls");
const { initialConfig } = require("../src/config/server") as typeof import("../src/config/server");
const { setActiveSlot } = require("../src/config/profileSlots") as typeof import("../src/config/profileSlots");
const { SLOT_SPAN } = require("../src/providers/profileIds") as typeof import("../src/providers/profileIds");

const server = Hapi.server();
const made: unknown[][] = [];
const active: string[] = [];
let link: string | null = "http://cdn.invalid/1.m3u8?token=1";

before(() => {
  initialConfig.providerType = "stalker";
  registerLiveCalls(server, async (...args) => { made.push(args); return link; }, (id) => { active.push(id); });
});

const call = async (route: string, payload: object, token: string | null = TOKEN) => {
  const res = await server.inject({ method: "POST", url: `/__front/${route}`, payload, headers: token ? { "x-portalcast-call": token } : {} });
  return { status: res.statusCode, body: JSON.parse(res.payload) };
};

test("a link is made for the command, or for a past programme", async () => {
  made.length = 0;
  assert.deepEqual(await call("channel-link", { cmd: "ffrt http://localhost/ch/1_" }), { status: 200, body: { url: link } });
  await call("channel-link", { cmd: "ffrt http://localhost/ch/1_", start: 1700000000, end: 1700003600 });
  assert.deepEqual(made, [["ffrt http://localhost/ch/1_"], ["ffrt http://localhost/ch/1_", 1700000000, 1700003600]]);
  link = null;
  assert.deepEqual(await call("channel-link", { cmd: "x" }), { status: 200, body: { url: null } });
});

test("the watchdog gets the portal's own id", async () => {
  active.length = 0;
  setActiveSlot(1);
  assert.equal((await call("active-channel", { id: String(SLOT_SPAN + 7) })).status, 200);
  setActiveSlot(0);
  await call("active-channel", { id: "8" });
  assert.deepEqual(active, ["7", "8"]);
});

test("what is no call is refused, and so is everybody else", async () => {
  made.length = 0; active.length = 0;
  for (const body of [{}, { cmd: "" }, { cmd: 7 }, { cmd: "x", start: 5 }, { cmd: "x", start: "5", end: "6" }, { cmd: "x", start: 0, end: 6 }]) {
    assert.equal((await call("channel-link", body)).status, 400, JSON.stringify(body));
  }
  for (const id of [7, "", "1".repeat(65)]) assert.equal((await call("active-channel", { id })).status, 400);
  for (const token of [null, "b".repeat(64)]) {
    assert.equal((await call("channel-link", { cmd: "x" }, token)).status, 404);
    assert.equal((await call("active-channel", { id: "7" }, token)).status, 404);
  }
  initialConfig.providerType = "xtream";
  assert.equal((await call("channel-link", { cmd: "x" })).status, 409);
  initialConfig.providerType = "stalker";
  assert.deepEqual([made, active], [[], []]);
});
