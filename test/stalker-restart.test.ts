// After a restart the Stalker client goes on with the stored session (providers/stalker.ts): within its hour
// as it is, later after a renewal, and never with another device's. The portal is in this process.
import { test, before, beforeEach, after } from "node:test";
import assert from "node:assert/strict";
import fs from "fs";
import os from "os";
import path from "path";

process.env.SQLITE_DB_PATH = fs.mkdtempSync(path.join(os.tmpdir(), "pc-stalker-restart-"));
process.env.LOG_LEVEL = "fatal";
process.env.API_RETRIES = "0";
const { initDB } = require("../src/db") as typeof import("../src/db");
const { initialConfig } = require("../src/config/server") as typeof import("../src/config/server");
const { httpClient } = require("../src/streaming/httpClient") as typeof import("../src/streaming/httpClient");
const { StalkerAPI } = require("../src/providers/stalker") as typeof import("../src/providers/stalker");
const { decryptSecret } = require("../src/auth/crypto") as typeof import("../src/auth/crypto");
const { SystemConfig } = require("../src/models/SystemConfig") as typeof import("../src/models/SystemConfig");
const { Token } = require("../src/models/Token") as typeof import("../src/models/Token");

const HOUR = 3600_000;
let asked: string[] = [];
let forgotten = false;
let shift = 0;
const realNow = Date.now, realAdapter = httpClient.defaults.adapter;
Date.now = () => realNow() + shift;
after(() => { Date.now = realNow; httpClient.defaults.adapter = realAdapter; });
httpClient.defaults.adapter = (async (config: any) => {
  const { action } = config.params;
  const token = String(config.headers.get("Authorization")).replace(/^Bearer ?/, "");
  asked.push(action);
  const body = action !== "handshake" && forgotten && token === "the first" ? "Authorization failed."
    : JSON.stringify({ js: action === "handshake" ? { token: forgotten ? "the second" : "the first", random: "r" } : action === "get_profile" ? { id: 7 } : { cmd: "ffmpeg http://cdn.invalid/1.ts" } });
  return { status: 200, statusText: "", headers: {}, config, request: {}, data: body };
}) as any;

/** What is written without anybody waiting for it is there. */
async function written(token: string) {
  for (let i = 0; i < 200; i++) {
    const [row, note] = [await Token.findOne(), await SystemConfig.findByPk("stalker_session")];
    if (row?.token === token && note && JSON.parse(decryptSecret((note.value as any).enc)).token === token) return;
    await new Promise((r) => setTimeout(r, 10));
  }
  assert.fail("the session was not stored");
}
/** A new client, as after a restart, asks for a link. */
async function linkAfterRestart(): Promise<string[]> {
  asked = [];
  const api = new StalkerAPI();
  void api.loadTokenFromDB(); // as at start-up: nobody waits for it
  await api.getMovieLink({ series: "0", id: 1, download: 0 });
  return asked;
}

before(async () => { await initDB(); });
beforeEach(async () => {
  Object.assign(initialConfig, { hostname: "portal.invalid", port: 80, contextPath: "", mac: "right", providerType: "stalker" });
  forgotten = false;
  await Token.destroy({ where: {} });
  await SystemConfig.destroy({ where: { key: "stalker_session" } });
  assert.deepEqual(await linkAfterRestart(), ["handshake", "get_profile", "create_link"]);
  await written("the first");
});

test("within its hour the stored session is used at once", async () => {
  shift += HOUR / 2;
  assert.deepEqual(await linkAfterRestart(), ["create_link"]);
});

test("after a day it is renewed first", async () => {
  shift += 24 * HOUR;
  assert.deepEqual(await linkAfterRestart(), ["get_profile", "create_link"]);
});

test("after a day, and the portal has forgotten it: then a handshake", async () => {
  shift += 24 * HOUR;
  forgotten = true;
  assert.deepEqual(await linkAfterRestart(), ["get_profile", "handshake", "get_profile", "create_link"]);
  await written("the second"); // nothing of this test may arrive in the next one
});

test("the note is about another token: renewed first", async () => {
  await Token.destroy({ where: {} });
  await Token.create({ token: "of before", isValid: true } as any);
  assert.deepEqual(await linkAfterRestart(), ["get_profile", "create_link"]);
  await written("of before");
});

test("another device's session is not used", async () => {
  initialConfig.mac = "another";
  assert.deepEqual(await linkAfterRestart(), ["handshake", "get_profile", "create_link"]);
});
