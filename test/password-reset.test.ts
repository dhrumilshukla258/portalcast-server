// A new password ends every sign-in made with the old one (routes/account/auth.ts reset-password).
import { test } from "node:test";
import assert from "node:assert/strict";
import crypto from "crypto";
import nodemailer from "nodemailer";

test("a password reset ends the account's sessions, and nobody else's", async () => {
  const { initDB } = await import("../src/db");
  await initDB();
  const Hapi = await import("@hapi/hapi");
  const { authRoutes } = await import("../src/routes/account/auth");
  const { User } = await import("../src/models/User");
  const { issueRefreshToken, activeSessions } = await import("../src/services/RefreshTokens");
  const { hashPassword } = await import("../src/auth/password");
  const { mintStreamToken, resolveStreamToken } = await import("../src/services/StreamTokens");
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
  const link = (viewer: string) => mintStreamToken("http://provider.example/film.mkv", viewer);
  const [theirs, byNumber, other] = [link("one@example.com"), link(`user:${one.id}`), link("two@example.com")];
  assert.equal((await reset("weak")).statusCode, 400);
  assert.equal((await activeSessions(one.id)).length, 2, "a refused password changes nothing");
  assert.equal((await reset("New-pass1!")).statusCode, 200);
  assert.equal((await activeSessions(one.id)).length, 0);
  assert.equal((await activeSessions(two.id)).length, 1);
  assert.deepEqual([theirs, byNumber, other].map((token) => !!resolveStreamToken(token)), [false, false, true], "their stream links end too");
});

test("a reset mail names the configured public address, whatever the request says", async () => {
  const mails: { to: string; text: string; html: string }[] = [];
  (nodemailer as any).createTransport = () => ({ sendMail: async (mail: any) => { mails.push(mail); } });
  const { initDB } = await import("../src/db");
  await initDB();
  const Hapi = await import("@hapi/hapi");
  const { authRoutes } = await import("../src/routes/account/auth");
  const { saveSetting, resetSetting } = await import("../src/config/settings");
  const { User } = await import("../src/models/User");
  for (const [key, value] of [["smtpHost", "127.0.0.1"], ["smtpUser", "robot@example.com"], ["smtpPass", "not used"]]) await saveSetting(key, value);
  await User.create({ email: "three@example.com", name: "Someone", role: "user", isActive: true, passwordHash: "x", salt: "x" } as any);
  const server = Hapi.server();
  server.route(authRoutes);
  const ask = async () => {
    const headers = { host: "elsewhere.example", "x-forwarded-host": "elsewhere.example", "x-forwarded-proto": "https" };
    const answer = await server.inject({ method: "POST", url: "/api/auth/forgot-password", headers, payload: { email: "three@example.com" } });
    assert.equal(answer.statusCode, 200);
    await new Promise((resolve) => setImmediate(resolve));
    const mail = mails.pop()!;
    assert.equal(mail.to, "three@example.com");
    const words = `${mail.text} ${mail.html}`;
    assert.ok(!words.includes("elsewhere"), words);
    return words;
  };

  await resetSetting("publicBaseUrl");
  const plain = await ask();
  assert.match(plain, /\n\/#\/reset-password\?token=[0-9a-f]{64}\n/);
  assert.ok(!plain.includes("://"), plain);
  await User.update({ resetTokenExpires: new Date(Date.now() + 49 * 60_000) } as any, { where: { email: "three@example.com" } });
  await saveSetting("publicBaseUrl", "https://play.example.com");
  assert.match(await ask(), /\nhttps:\/\/play\.example\.com\/#\/reset-password\?token=[0-9a-f]{64}\n/);
});

test("a reset ends access tokens and approved pairing codes, and a new sign-in counts at once", async () => {
  const Hapi = await import("@hapi/hapi");
  const { authRoutes } = await import("../src/routes/account/auth");
  const { decideAccess } = await import("../src/auth/routeGate");
  const { accountStatus } = await import("../src/auth/accountStatus");
  const { accessTokenFor } = await import("../src/auth/accessToken");
  const { User } = await import("../src/models/User");
  const { DeviceCode } = await import("../src/models/DeviceCode");
  const { hashPassword } = await import("../src/auth/password");
  const { hash, salt } = hashPassword("Old-pass1!");
  const user = await User.create({ email: "four@example.com", name: "Someone", role: "user", isActive: true, passwordHash: hash, salt } as any);
  const server = Hapi.server();
  server.route(authRoutes);
  const post = (url: string, payload: object, token?: string) =>
    server.inject({ method: "POST", url, payload, headers: token ? { authorization: `Bearer ${token}` } : {} });
  const isLetIn = async (token: string) => (await decideAccess("get", "/api/v2/movies", `Bearer ${token}`, accountStatus)).access === "allowed";
  const approve = async (code: string, token: string) => {
    await DeviceCode.create({ deviceCode: code, userCode: code, status: "pending", expiresAt: new Date(Date.now() + 60_000) } as any);
    return (await post("/api/auth/device/authorize", { userCode: code }, token)).statusCode;
  };

  const old = accessTokenFor(user);
  assert.equal(await isLetIn(old), true);
  assert.equal(await approve("AAAAAA", old), 200);
  const token = "b".repeat(64);
  await user.update({ resetToken: crypto.createHash("sha256").update(token).digest("hex"), resetTokenExpires: new Date(Date.now() + 60_000) } as any);
  assert.equal((await post("/api/auth/reset-password", { token, password: "New-pass1!" })).statusCode, 200);
  assert.equal(await isLetIn(old), false);
  assert.equal(await DeviceCode.findByPk("AAAAAA"), null, "nothing left for a TV to pick up");
  assert.equal(await approve("BBBBBB", old), 401);
  assert.equal((await post("/api/auth/reset-password", { token, password: "New-pass1!" })).statusCode, 400, "used");

  const signedIn = JSON.parse((await post("/api/auth/login", { email: "four@example.com", password: "New-pass1!" })).payload);
  assert.equal(await isLetIn(signedIn.accessToken), true);
  assert.equal(await approve("CCCCCC", signedIn.accessToken), 200);
  assert.equal(await isLetIn(signedIn.refreshToken), false, "a refresh token is no access token");
});
