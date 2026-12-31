// An account that becomes an admin's by a sign-in (routes/account/auth.ts `becomeAdmin`), and an admin who signs somebody out
// everywhere (routes/admin/security.ts).
import { test } from "node:test";
import assert from "node:assert/strict";

const ADMIN_PASSWORD = "the admin password";
const OWN = "Right-horse9!";

async function world() {
  const { initDB } = await import("../src/db");
  await initDB();
  const Hapi = await import("@hapi/hapi");
  const { authRoutes } = await import("../src/routes/account/auth");
  const { securityRoutes } = await import("../src/routes/admin/security");
  const { User } = await import("../src/models/User");
  const { hashPassword } = await import("../src/auth/password");
  const server = Hapi.server();
  server.route([...authRoutes, ...securityRoutes]);
  const account = (email: string, role: string, isActive: boolean) => {
    const { hash, salt } = hashPassword(OWN);
    return User.create({ email, name: "Someone", role, isActive, passwordHash: hash, salt, resetToken: "r" } as any);
  };
  const post = (url: string, payload: object, token?: string) =>
    server.inject({ method: "POST", url, payload, headers: token ? { authorization: `Bearer ${token}` } : {} });
  return { account, post };
}

test("whatever was set up on an account that nobody had let in ends when it becomes an admin's", async () => {
  const { account, post } = await world();
  const { OAuth2Client } = await import("google-auth-library");
  const { issueRefreshToken, activeSessions } = await import("../src/services/RefreshTokens");
  const { accountStatus } = await import("../src/auth/accountStatus");
  const { decideAccess } = await import("../src/auth/routeGate");
  process.env.ADMIN_PASSWORD = ADMIN_PASSWORD;
  const before = OAuth2Client.prototype.verifyIdToken;
  let n = 0;
  try {
    for (const [isGoogle, role, isActive] of [
      [false, "user", false], [false, "admin", false], [false, "user", true],
      [true, "user", false], [true, "admin", false], [true, "user", true],
    ] as const) {
      const name = `google ${isGoogle}, ${role}, active ${isActive}`;
      const email = `boss${++n}@example.com`;
      process.env.ADMIN_EMAIL = email;
      const user = await account(email, role, isActive);
      await issueRefreshToken(user.id, "web" as any);
      (OAuth2Client.prototype as any).verifyIdToken = async () => ({ getPayload: () => ({ email, email_verified: true }) });
      const answer = isGoogle ? await post("/api/auth/google", { idToken: "one" }) : await post("/api/auth/login", { email, password: ADMIN_PASSWORD });
      await user.reload();
      const kept = [!!user.isActive, !!user.passwordHash, !!user.salt, !!user.resetToken];
      if (isGoogle && role === "admin") {
        // Another admin switched this one off: Google does not undo that.
        assert.equal(answer.statusCode, 403, name);
        assert.deepEqual(kept, [false, true, true, true], name);
        continue;
      }
      assert.equal(answer.statusCode, 200, name);
      assert.equal(user.role, "admin", name);
      assert.deepEqual(kept, [true, isActive, isActive, isActive], name);
      assert.equal((await activeSessions(user.id)).length, isActive ? 2 : 1, name);
      const { accessToken } = JSON.parse(answer.payload);
      assert.equal((await decideAccess("get", "/api/v2/movies", `Bearer ${accessToken}`, accountStatus)).access, "allowed", name);
      assert.equal((await post("/api/auth/login", { email, password: OWN })).statusCode, isActive ? 200 : 401, name);
    }
  } finally {
    OAuth2Client.prototype.verifyIdToken = before;
    delete process.env.ADMIN_PASSWORD;
    delete process.env.ADMIN_EMAIL;
  }
});

test("somebody signed out everywhere by an admin loses their stream links too", async () => {
  const { account, post } = await world();
  const { accessTokenFor } = await import("../src/auth/accessToken");
  const { mintStreamToken, resolveStreamToken } = await import("../src/services/StreamTokens");
  const [admin, viewer] = [await account("desk@example.com", "admin", true), await account("viewer@example.com", "user", true)];
  const link = (name: string) => mintStreamToken("http://provider.example/film.mkv", name);
  const links = [link("viewer@example.com"), link(`user:${viewer.id}`), link("desk@example.com")];
  const answer = await post(`/api/admin/security/sessions/${viewer.id}/revoke`, {}, accessTokenFor(admin));
  assert.equal(answer.statusCode, 200);
  assert.deepEqual(links.map((token) => !!resolveStreamToken(token)), [false, false, true]);
});

test("an account that is switched off while its admin signs in starts over too", async () => {
  const { account, post } = await world();
  const { User } = await import("../src/models/User");
  const email = "meanwhile@example.com";
  process.env.ADMIN_PASSWORD = ADMIN_PASSWORD;
  process.env.ADMIN_EMAIL = email;
  const find = User.findOne;
  try {
    const user = await account(email, "user", true);
    (User as any).findOne = async function (...asked: any[]) {
      User.findOne = find;
      const found = await (find as any).apply(User, asked);
      await User.update({ isActive: false }, { where: { id: user.id } });
      return found;
    };
    assert.equal((await post("/api/auth/login", { email, password: ADMIN_PASSWORD })).statusCode, 200);
    await user.reload();
    assert.deepEqual([user.role, !!user.isActive, user.passwordHash, user.resetToken], ["admin", true, null, null]);
  } finally {
    User.findOne = find;
    delete process.env.ADMIN_PASSWORD;
    delete process.env.ADMIN_EMAIL;
  }
});
