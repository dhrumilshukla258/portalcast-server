// What the admin routes give out (routes/account/userManagement.ts) and what the config stamp is.
import { test } from "node:test";
import assert from "node:assert/strict";

test("sessions carry no stream address, users only the listed fields, a deleted account takes its own rows", async () => {
  const { initDB } = await import("../src/db");
  await initDB();
  const Hapi = await import("@hapi/hapi");
  const { userManagementRoutes, USER_FIELDS } = await import("../src/routes/account/userManagement");
  const { User } = await import("../src/models/User");
  const { UserProgress } = await import("../src/models/UserProgress");
  const { SubtitleChoice } = await import("../src/models/SubtitleChoice");
  const { accessTokenFor } = await import("../src/auth/accessToken");
  const { streamTracker } = await import("../src/services/StreamTracker");
  const { sequelize } = await import("../src/db");
  const server = Hapi.server();
  server.route(userManagementRoutes);
  const account = (email: string, role: string) => User.create({ email, name: "Someone", role, isActive: true, passwordHash: "x", salt: "y" } as any);
  const [boss, anna, ben] = [await account("boss@example.com", "admin"), await account("anna@example.com", "user"), await account("ben@example.com", "user")];
  const headers = { authorization: `Bearer ${accessTokenFor(boss)}` };

  // Sessions: the name stays, the address (which may hold a login) does not.
  streamTracker.touch("vod", "10.0.0.1", "http://host.example/movie/someone/secret-word/12.mp4", "Anna", { kind: "movie", label: "Film One" });
  const streams = JSON.parse((await server.inject({ method: "GET", url: "/api/admin/streams", headers })).payload);
  assert.equal(streams.count, 1);
  assert.equal(streams.sessions[0].label, "Film One");
  assert.ok(!JSON.stringify(streams).includes("secret-word") && !JSON.stringify(streams).includes("host.example"));
  assert.ok(streams.sessions[0].key && streams.sessions[0].resource === "unknown");

  // Users: only the listed fields.
  const list = JSON.parse((await server.inject({ method: "GET", url: "/api/admin/users", headers })).payload);
  assert.ok(list.length >= 3);
  for (const u of list) for (const k of Object.keys(u)) assert.ok((USER_FIELDS as readonly string[]).includes(k), k);

  // The same fields after making and changing an account.
  const send = (method: string, url: string, body: unknown) => server.inject({ method, url, headers, payload: JSON.stringify(body) });
  const made = JSON.parse((await send("POST", "/api/admin/users", { email: "new@example.com", name: "New", password: "ten letters" })).payload);
  const changed = JSON.parse((await send("PUT", `/api/admin/users/${ben.id}`, { name: "Benjamin" })).payload);
  assert.deepEqual([made.email, changed.name], ["new@example.com", "Benjamin"]);
  for (const u of [made, changed]) for (const k of Object.keys(u)) assert.ok((USER_FIELDS as readonly string[]).includes(k), k);

  // Deleting an account removes its progress, My List and subtitle choices, and only those.
  for (const u of [anna, ben]) {
    await UserProgress.create({ userId: u.id, profileId: 1, mediaId: "movie_1", progress: 5, completed: false } as any);
    await sequelize.query("INSERT INTO user_list (userId, profileId, contentId, addedAt) VALUES (?, 1, 'movie_1', 1)", { replacements: [u.id] });
    await SubtitleChoice.create({ userId: u.id, profileId: 1, itemType: "movie", itemId: "movie_1", lang: "en", subtitleKey: "k1", delayMs: 0 } as any);
  }
  const res = await server.inject({ method: "DELETE", url: `/api/admin/users/${anna.id}`, headers });
  assert.equal(res.statusCode, 200);
  const count = async (table: string, id: number) => ((await sequelize.query(`SELECT COUNT(*) AS n FROM ${table} WHERE userId = ?`, { replacements: [id], type: "SELECT" as any })) as any[])[0].n;
  for (const t of ["user_progress", "user_list", "subtitle_choices"]) {
    assert.equal(await count(t, anna.id), 0, t);
  }
  assert.equal(await count("user_progress", ben.id), 1);
  assert.equal(await count("user_list", ben.id), 1);
});

test("the config stamp is a keyed digest, the same for the same config and not the config's own hash", async () => {
  const { configStamp } = await import("../src/infra/configStamp");
  const crypto = await import("crypto");
  const cfg = { url: "http://host.example", user: "someone", password: "p" };
  assert.equal(configStamp(cfg), configStamp({ ...cfg }));
  assert.notEqual(configStamp(cfg), configStamp({ ...cfg, password: "q" }));
  assert.notEqual(configStamp(cfg), crypto.createHash("md5").update(JSON.stringify(cfg)).digest("hex"));
  assert.equal(configStamp(cfg).length, 64);
  // Its key signs stamps only: no stamp is a signature a sign-in token could carry.
  const { verifyJWT } = await import("../src/auth/jwt");
  const { serverSecret } = await import("../src/infra/serverSecret");
  assert.notEqual(configStamp(cfg), crypto.createHmac("sha256", serverSecret).update(JSON.stringify(cfg)).digest("hex"));
  const body = Buffer.from(JSON.stringify({ role: "admin" })).toString("base64url");
  const text = JSON.stringify({ a: `x.${body}` });
  const [head] = text.split(".");
  const sig = crypto.createHmac("sha256", serverSecret).update(`${head}.${body}`).digest("base64url");
  assert.equal(verifyJWT(`${head}.${body}.${sig}`), false, "only base64url parts are read");
});
