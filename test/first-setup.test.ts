// The first set-up (routes/account/setup.ts) and the sign-in bucket's address (infra/clientIp.ts).
import { test, before } from "node:test";
import assert from "node:assert/strict";
import { bucketAddress } from "../src/infra/clientIp";

delete process.env.ADMIN_PASSWORD;
delete process.env.ADMIN_EMAIL;

before(async () => {
  const { initDB } = await import("../src/db");
  await initDB();
});

test("two first set-ups at once give one admin, and it stays done without them", async () => {
  const Hapi = await import("@hapi/hapi");
  const { setupRoutes, needsSetup, noteSetup } = await import("../src/routes/account/setup");
  const { User } = await import("../src/models/User");
  const server = Hapi.server();
  server.route(setupRoutes);
  await noteSetup();
  assert.equal(await needsSetup(), true);
  const setUp = (n: number) => server.inject({ method: "POST", url: "/api/auth/setup", payload: { email: `boss${n}@example.com`, password: "ten letters" } });
  const codes = (await Promise.all([1, 2, 3].map(setUp))).map((r) => r.statusCode).sort();
  assert.deepEqual(codes, [200, 409, 409]);
  assert.equal(await User.count(), 1);
  await User.destroy({ where: {} });
  await noteSetup();
  assert.equal(await needsSetup(), false);
  assert.equal((await setUp(4)).statusCode, 409);
});

test("a server from before the mark is done once it has any account", async () => {
  const { needsSetup, noteSetup } = await import("../src/routes/account/setup");
  const { SystemConfig } = await import("../src/models/SystemConfig");
  const { User } = await import("../src/models/User");
  const forget = () => SystemConfig.destroy({ where: { key: "setupDone" } });
  await forget();
  await noteSetup();
  assert.equal(await needsSetup(), true, "no account");
  // Somebody signs up on a new server before its admin is there.
  await User.create({ email: "u@example.com", role: "user" } as any);
  await noteSetup();
  assert.equal(await needsSetup(), true);
  await forget();
  await noteSetup();
  assert.equal(await needsSetup(), false);
});

test("an IPv6 network shares one sign-in bucket", () => {
  assert.equal(bucketAddress("203.0.113.9"), "203.0.113.9");
  assert.equal(bucketAddress("2001:db8:1:2::1"), "2001:db8:1:2::/64");
  assert.equal(bucketAddress("2001:0db8:1:2:ffff:1:2:3"), "2001:db8:1:2::/64");
  assert.equal(bucketAddress("2001:db8::9"), "2001:db8:0:0::/64");
  assert.equal(bucketAddress("::1"), "0:0:0:0::/64");
});
