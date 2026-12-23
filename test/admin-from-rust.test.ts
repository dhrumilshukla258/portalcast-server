// What Admin changed while the front door answers it (`RUST_LEAVE` without `settings`, `users`, `content`): the rows are
// written there (rust/crates/admin/src), and this server hears of it before the admin has the answer. Each of its copies
// is filled here first, then the row is written the way Rust writes it, past Sequelize, then the call comes. The front
// door is a small server here, which keeps the answer stamps it is sent.
import { test, before, after } from "node:test";
import assert from "node:assert/strict";
import crypto from "node:crypto";
import http from "node:http";
import type { AddressInfo } from "node:net";
import type { Server } from "@hapi/hapi";

const TOKEN = crypto.randomBytes(32).toString("hex");
const AT = "2026-12-23 10:00:00.000 +00:00";
const stamps: any[] = [];
const front = http.createServer((req, res) => {
  let text = "";
  req.on("data", (d) => { text += d; });
  req.on("end", () => {
    if (req.url === "/answers/stamp") stamps.push(JSON.parse(text));
    res.statusCode = 204;
    res.end();
  });
});
let server: Server;

async function sql(text: string, replacements: unknown[] = []): Promise<void> {
  const { sequelize } = await import("../src/db");
  await sequelize.query(text, { replacements });
}

/** A call of the front door's; what was sent to it by the time it is answered. */
async function told(path: string, payload: object): Promise<any> {
  stamps.length = 0;
  const said = await server.inject({ method: "POST", url: `/__front/${path}`, headers: { "x-portalcast-call": TOKEN }, payload });
  assert.equal(said.statusCode, 200, path);
  return stamps.at(-1);
}

before(async () => {
  await new Promise<void>((done) => front.listen(0, "127.0.0.1", done));
  // Before src/ is loaded: infra/frontDoor.ts reads them once.
  process.env.PORTALCAST_FRONT_TOKEN = TOKEN;
  process.env.PORTALCAST_CONTROL_PORT = String((front.address() as AddressInfo).port);
  delete process.env.SUBDL_API_KEY;
  const { initDB } = await import("../src/db");
  const { loadSettings } = await import("../src/config/settings");
  const { registerViewerSync } = await import("../src/infra/viewerSync");
  const { ConfigProfile } = await import("../src/models/ConfigProfile");
  const Hapi = await import("@hapi/hapi");
  await initDB();
  await loadSettings();
  await ConfigProfile.create({ id: 1, name: "A", config: {}, isActive: true } as any);
  server = Hapi.server();
  registerViewerSync(server);
});
after(() => { front.close(); front.closeAllConnections(); });

test("a saved and a reset setting count at once, and what the front door carries of them is there first", async () => {
  const { setting, onSettingChange } = await import("../src/config/settings");
  const { encryptSecret } = await import("../src/auth/crypto");
  const heard: string[] = [];
  onSettingChange((key) => { heard.push(key); });
  assert.equal(setting("subdlKey"), "");
  const key = crypto.randomBytes(9).toString("hex");
  await sql("INSERT INTO system_config (key, value, createdAt, updatedAt) VALUES (?, ?, ?, ?)", ["setting:subdlKey", JSON.stringify({ enc: encryptSecret(JSON.stringify(key)) }), AT, AT]);
  const stamp = await told("setting-saved", { key: "subdlKey" });
  assert.equal(setting("subdlKey"), key);
  assert.deepEqual(heard, ["subdlKey"]);
  assert.equal(stamp?.small.subdl, true, "the front door has it before the admin has the answer");

  await sql("DELETE FROM system_config WHERE key = 'setting:subdlKey'");
  assert.equal((await told("setting-saved", { key: "subdlKey" }))?.small.subdl, false);
  assert.equal(setting("subdlKey"), "");
});

test("a hidden title and a hidden category are gone from every copy", async () => {
  const { getHiddenContentKeySet, getAllContentOverrides, getHiddenGenreIds, categoryHolds, overridesGeneration } = await import("../src/content/overrides");
  assert.equal((await getHiddenContentKeySet()).size, 0);
  assert.equal((await getAllContentOverrides("movie")).size, 0);
  assert.equal((await getHiddenGenreIds("movie")).size, 0);
  assert.equal((await categoryHolds()).size, 0);
  const generation = overridesGeneration();
  await sql("INSERT INTO content_overrides (item_key, item_type, display_name, hidden, createdAt, updatedAt) VALUES ('movie_7', 'movie', NULL, 1, ?, ?)", [AT, AT]);
  await sql("INSERT INTO genre_overrides (genre_key, hidden, virtual, createdAt, updatedAt) VALUES ('p1:movie_5', 1, 0, ?, ?)", [AT, AT]);
  await sql("INSERT INTO genre_overrides (genre_key, hidden, virtual, holds, createdAt, updatedAt) VALUES ('p1:vod_6', 0, 0, 'series', ?, ?)", [AT, AT]);
  await told("overrides-changed", {});
  assert.deepEqual([...(await getHiddenContentKeySet())], ["movie_7"]);
  assert.ok((await getAllContentOverrides("movie")).get("movie_7")?.hidden);
  assert.deepEqual([...(await getHiddenGenreIds("movie"))], ["5"]);
  assert.equal((await categoryHolds()).get("6"), "series");
  assert.ok(overridesGeneration() > generation, "the version of the apps' lists moves");
});

test("a viewer's links end, whoever holds them, and only those until then", async () => {
  const { mintStreamToken, mintOrReuseStreamToken, letTokenGo, resolveStreamToken, setTokenOwner } = await import("../src/services/StreamTokens");
  const theirs = mintStreamToken("http://a.invalid/1", "a@b"), others = mintStreamToken("http://a.invalid/1", "c@d");
  // Handed over: only what is needed to give it out again is left here.
  setTokenOwner({ changed() {}, used: () => true, verdict: () => null });
  const channel = mintOrReuseStreamToken("ch1", "a@b");
  letTokenGo(channel);
  assert.equal(mintOrReuseStreamToken("ch1", "a@b"), channel);
  const at = Date.now();
  await told("viewer-ended", { viewers: ["a@b", "user:2"], at });
  assert.equal(resolveStreamToken(theirs), null);
  assert.ok(resolveStreamToken(others));
  const next = mintOrReuseStreamToken("ch1", "a@b");
  assert.notEqual(next, channel, "a new sign-in gets a link that works");
  // Said again, late: the new one stays.
  await told("viewer-ended", { viewers: ["a@b", "user:2"], at: at - 1 });
  assert.ok(resolveStreamToken(next));
  setTokenOwner(null);
});

test("a deleted account's history leaves everybody's Home", async () => {
  const { viewerGenerationOf, viewersReady, allViewerRows } = await import("../src/content/viewers");
  await sql("INSERT INTO user_progress (userId, profileId, mediaId, progress, completed, meta, createdAt, updatedAt) VALUES (2, 1, '7', 60, 1, '{}', ?, ?)", [AT, AT]);
  await viewersReady();
  assert.equal(allViewerRows().length, 1);
  const before = viewerGenerationOf(1, 1);
  await sql("DELETE FROM user_progress WHERE userId = 2");
  await told("viewer-changed", { generation: 1, watched: 1, hidden: 0, own: { "2:1": 1 }, preferences: [] });
  assert.notEqual(viewerGenerationOf(1, 1), before, "another viewer's Home is made anew");
  await viewersReady();
  assert.equal(allViewerRows().length, 0);
});
