// An admin who sets a password ends the sign-ins made with the old one (routes/account/userManagement.ts).
import { test } from "node:test";
import assert from "node:assert/strict";

test("setting a password ends that person's sign-ins; setting one's own gives a new one", async () => {
  const { initDB } = await import("../src/db");
  await initDB();
  const Hapi = await import("@hapi/hapi");
  const { userManagementRoutes } = await import("../src/routes/account/userManagement");
  const { User } = await import("../src/models/User");
  const { DeviceCode } = await import("../src/models/DeviceCode");
  const { RefreshToken } = await import("../src/models/RefreshToken");
  const { issueRefreshToken, rotateRefreshToken, activeSessions } = await import("../src/services/RefreshTokens");
  const { accessTokenFor } = await import("../src/auth/accessToken");
  const { accountStatus } = await import("../src/auth/accountStatus");
  const { decideAccess } = await import("../src/auth/routeGate");
  const server = Hapi.server();
  server.route(userManagementRoutes);
  const account = (email: string, role: string) => User.create({ email, name: "Someone", role, isActive: true } as any);
  const [boss, anna] = [await account("boss@example.com", "admin"), await account("anna@example.com", "user")];
  const isLetIn = async (token: string) => (await decideAccess("get", "/api/v2/movies", `Bearer ${token}`, accountStatus)).access === "allowed";

  const older = [await issueRefreshToken(boss.id, "tv"), await issueRefreshToken(boss.id, "web")];
  const bossToken = accessTokenFor(boss);
  const annaRefresh = await issueRefreshToken(anna.id, "web");
  const annaToken = accessTokenFor(anna);
  for (const user of [boss, anna]) {
    await DeviceCode.create({ deviceCode: `d${user.id}`, userCode: `C${user.id}`, status: "authorized", userId: user.id, expiresAt: new Date(Date.now() + 60_000) } as any);
  }
  const put = (id: number, payload: object) =>
    server.inject({ method: "PUT", url: `/api/admin/users/${id}`, payload, headers: { authorization: `Bearer ${bossToken}` } });

  assert.equal((await put(anna.id, { name: "Anna" })).statusCode, 200);
  assert.equal((await put(anna.id, { password: "short" })).statusCode, 400);
  assert.equal((await activeSessions(anna.id)).length, 1, "nothing ends without a new password");
  assert.equal(await isLetIn(annaToken), true);
  assert.equal((await put(anna.id, { password: "New-pass1!" })).statusCode, 200);
  assert.equal((await activeSessions(anna.id)).length, 0);
  assert.equal(await isLetIn(annaToken), false);
  assert.equal((await rotateRefreshToken(annaRefresh)).ok, false);
  assert.deepEqual((await DeviceCode.findAll()).map((c) => c.userId), [boss.id]);
  assert.equal((await activeSessions(boss.id)).length, 2, "nobody else's");

  const answer = await put(boss.id, { password: "Own-pass1!" });
  assert.equal(answer.statusCode, 200);
  const { accessToken, refreshToken, passwordHash } = JSON.parse(answer.payload);
  assert.equal(passwordHash, undefined);
  assert.equal((await activeSessions(boss.id)).length, 1, "the new one");
  assert.equal(await DeviceCode.count(), 0);
  assert.equal(await isLetIn(bossToken), false);
  assert.equal(await isLetIn(accessToken), true);
  for (const token of older) assert.equal((await rotateRefreshToken(token)).ok, false);
  assert.equal((await rotateRefreshToken(refreshToken)).ok, true);
});
