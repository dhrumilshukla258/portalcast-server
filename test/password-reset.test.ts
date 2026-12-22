// A new password ends every sign-in made with the old one (routes/account/auth.ts reset-password).
import { test } from "node:test";
import assert from "node:assert/strict";
import crypto from "crypto";

test("a password reset ends the account's sessions, and nobody else's", async () => {
  const { initDB } = await import("../src/db");
  await initDB();
  const Hapi = await import("@hapi/hapi");
  const { authRoutes } = await import("../src/routes/account/auth");
  const { User } = await import("../src/models/User");
  const { issueRefreshToken, activeSessions } = await import("../src/services/RefreshTokens");
  const { hashPassword } = await import("../src/auth/password");
  const account = async (email: string) => {
    const { hash, salt } = hashPassword("Old-pass1!");
    return User.create({ email, name: "Someone", role: "user", isActive: true, passwordHash: hash, salt } as any);
  };
  const [one, two] = [await account("one@example.com"), await account("two@example.com")];
  for (const user of [one, one, two]) await issueRefreshToken(user.id, "web" as any);
  assert.equal((await activeSessions(one.id)).length, 2);

  const token = "a".repeat(64);
  await one.update({ resetToken: crypto.createHash("sha256").update(token).digest("hex"), resetTokenExpires: new Date(Date.now() + 60_000) } as any);
  const server = Hapi.server();
  server.route(authRoutes);
  const reset = (password: string) => server.inject({ method: "POST", url: "/api/auth/reset-password", payload: { token, password } });
  assert.equal((await reset("weak")).statusCode, 400);
  assert.equal((await activeSessions(one.id)).length, 2, "a refused password changes nothing");
  assert.equal((await reset("New-pass1!")).statusCode, 200);
  assert.equal((await activeSessions(one.id)).length, 0);
  assert.equal((await activeSessions(two.id)).length, 1);
});
