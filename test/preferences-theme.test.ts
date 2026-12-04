// PUT /api/user/preferences keeps the theme every client draws (routes/account/user.ts), only
// the known ones.
import { test } from "node:test";
import assert from "node:assert/strict";

test("preferences.theme: saved when known, dropped otherwise, other keys untouched", async () => {
  const { initDB } = await import("../src/db");
  const { loadSettings } = await import("../src/config/settings");
  await initDB();
  await loadSettings();
  const { createJWT } = await import("../src/auth/jwt");
  const { User } = await import("../src/models/User");
  const user = await User.create({ email: "t@example.com", name: "T", role: "user", isActive: true } as any);
  const Hapi = await import("@hapi/hapi");
  const { userRoutes } = await import("../src/routes/account/user");
  const server = Hapi.server();
  server.route(userRoutes);
  const headers = { authorization: `Bearer ${createJWT({ userId: user.id, email: user.email, role: user.role }, 600)}` };
  const put = async (payload: object) =>
    JSON.parse((await server.inject({ method: "PUT", url: "/api/user/preferences", headers, payload })).payload).preferences;

  assert.equal((await put({ theme: "minimal", favorites: ["1"] })).theme, "minimal");
  const kept = await put({ theme: "glitter" });
  assert.equal(kept.theme, "minimal");
  assert.deepEqual(kept.favorites, ["1"]);
  assert.equal((await put({ theme: { toString: "x" } })).theme, "minimal");
  assert.equal((await put({ theme: "console" })).theme, "console");
  await user.reload();
  assert.equal(user.preferences?.theme, "console");
});
