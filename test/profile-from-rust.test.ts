// The provider's profiles when the Rust front door changes them (rust/src/admin_profiles.rs): what it says after a
// change (infra/profileCalls.ts) counts here at once, and nothing is said back to it about the provider.
import { test, before, after } from "node:test";
import assert from "node:assert/strict";
import crypto from "node:crypto";
import fs from "node:fs";
import http from "node:http";
import os from "node:os";
import path from "node:path";
import type { AddressInfo } from "node:net";
import type { Server } from "@hapi/hapi";

const TOKEN = crypto.randomBytes(32).toString("hex");
const asked: string[] = [];
const frontDoor = http.createServer((req, res) => {
  req.resume();
  req.on("end", () => {
    asked.push(`${req.method} ${req.url}`);
    res.writeHead(200, { "content-type": "application/json" }).end(JSON.stringify({ ok: true }));
  });
});
let server: Server;
const say = (payload: object, token = TOKEN) =>
  server.inject({ method: "POST", url: "/__front/profile-changed", headers: { "x-portalcast-call": token }, payload });

/** As the front door writes it: no hook of a model here sees it. */
async function written(sql: string, bind: unknown[] = []): Promise<void> {
  const { sequelize } = await import("../src/db");
  await sequelize.query(sql, { bind });
}

before(async () => {
  await new Promise<void>((resolve) => frontDoor.listen(0, "127.0.0.1", resolve));
  Object.assign(process.env, {
    PORTALCAST_FRONT_TOKEN: TOKEN,
    PORTALCAST_CONTROL_PORT: String((frontDoor.address() as AddressInfo).port),
    PORTALCAST_PROVIDER: "rust",
    PORTALCAST_M3U: "rust",
    PORTALCAST_LISTS: "rust",
    SQLITE_DB_PATH: fs.mkdtempSync(path.join(os.tmpdir(), "pc-profile-from-rust-")),
    LOG_LEVEL: "silent",
  });
  delete process.env.PORTALCAST_CONTROL_SOCKET;
  const { initDB } = await import("../src/db");
  await initDB();
  const { ConfigProfile } = await import("../src/models/ConfigProfile");
  await ConfigProfile.destroy({ where: {} });
  for (const [id, name] of [[1, "One"], [2, "Two"]] as const) {
    const config = { providerType: "stalker", hostname: `${name.toLowerCase()}.invalid`, port: 80, mac: "00:1A:79:00:00:01" };
    await ConfigProfile.create({ id, name, config, isActive: id === 1, isEnabled: true } as any);
  }
  const { loadActiveProfileFromDB } = await import("../src/config/server");
  assert.equal(await loadActiveProfileFromDB(), true);
  const Hapi = await import("@hapi/hapi");
  const { registerProfileCalls } = await import("../src/infra/profileCalls");
  server = Hapi.server();
  registerProfileCalls(server);
});
after(() => { frontDoor.closeAllConnections(); frontDoor.close(); });

test("a profile the front door made active is the one asked about here", async () => {
  const { getActiveProfileId } = await import("../src/routes/stalkerV2/shared");
  const { initialConfig } = await import("../src/config/server");
  const { serverManager } = await import("../src/serverManager");
  assert.equal(await getActiveProfileId(), 1);
  assert.equal(initialConfig.hostname, "one.invalid");
  await written("UPDATE config_profiles SET isActive = (id = 2)");
  await written("INSERT INTO system_config (key, value, createdAt, updatedAt) VALUES ('profile_id_slots', $1, '', '') ON CONFLICT (key) DO UPDATE SET value = excluded.value", [JSON.stringify({ 1: 0, 2: 1 })]);

  assert.equal((await say({ missing: false }, "wrong")).statusCode, 404);
  assert.equal((await say({})).statusCode, 400);
  assert.equal(initialConfig.hostname, "one.invalid");

  asked.length = 0;
  assert.equal((await say({ missing: false })).statusCode, 200);
  assert.equal(initialConfig.hostname, "two.invalid");
  assert.equal(await getActiveProfileId(), 2);
  assert.equal(serverManager.providerSlot(), 1);
  assert.equal(serverManager.missing, null);
  assert.ok(asked.includes("POST /answers/stamp"), String(asked));
  assert.ok(!asked.some((call) => call.includes("/provider/")), "the provider is taken already");
});

test("a provider without a client counts as missing until the front door has one", async () => {
  const { serverManager } = await import("../src/serverManager");
  assert.equal((await say({ missing: true })).statusCode, 200);
  assert.match(String(serverManager.missing), /no client/);
  assert.equal((await say({ missing: false })).statusCode, 200);
  assert.equal(serverManager.missing, null);
});

test("title words the front door saved for the active profile are applied", async () => {
  const { currentTitleWordEdits } = await import("../src/content/titleClean");
  await written("INSERT INTO system_config (key, value, createdAt, updatedAt) VALUES ('title_words_2', $1, '', '')", [JSON.stringify({ tags: { add: ["shiny"] } })]);
  assert.equal((await say({ missing: false })).statusCode, 200);
  assert.deepEqual(currentTitleWordEdits()?.tags?.add, ["shiny"]);
});

test("a profile that cannot be read is said to be so", async () => {
  await written("ALTER TABLE config_profiles RENAME TO away");
  try {
    assert.equal((await say({ missing: false })).statusCode, 500);
  } finally {
    await written("ALTER TABLE away RENAME TO config_profiles");
  }
});
