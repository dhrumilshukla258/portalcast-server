// Which provider profile is active (config/server.ts switchProfile): one, also when it was the active one already.
import test from "node:test";
import assert from "node:assert/strict";

test("one profile is active after a switch, also to the one that already is", async () => {
  const { sequelize } = await import("@/db/index");
  const { ConfigProfile } = await import("@/models/ConfigProfile");
  await sequelize.sync();
  const { switchProfile } = await import("@/config/server");
  const config = { hostname: "tv.example", port: 80, contextPath: "", mac: "", providerType: "xtream" };
  const one = await ConfigProfile.create({ name: "One", config, isActive: true, isEnabled: true } as any);
  const two = await ConfigProfile.create({ name: "Two", config, isActive: false, isEnabled: true } as any);
  const active = async () => (await ConfigProfile.findAll({ where: { isActive: true } })).map((p) => p.id);

  assert.equal((await switchProfile(one.id)).isActive, true);
  assert.deepEqual(await active(), [one.id]);
  assert.equal((await switchProfile(two.id)).isActive, true);
  assert.deepEqual(await active(), [two.id]);
  await assert.rejects(switchProfile(9999));
  assert.deepEqual(await active(), [two.id]);
});

test("a profile that leaves something out does not get it from the one before", async () => {
  await import("@/db/index");
  const { ConfigProfile } = await import("@/models/ConfigProfile");
  const { switchProfile, initialConfig } = await import("@/config/server");
  const base = { port: 80, contextPath: "", providerType: "xtream" };
  const before = { ...base, hostname: "one.example", mac: "00:1A:79:00:00:01", username: "ann", password: "first-one", xmltvUrl: "http://one.example/guide.xml" };
  const full = await ConfigProfile.create({ name: "Full", config: before, isActive: false, isEnabled: true } as any);
  const bare = await ConfigProfile.create({ name: "Bare", config: { ...base, hostname: "two.example" }, isActive: false, isEnabled: true } as any);
  await switchProfile(full.id);
  assert.equal(initialConfig.password, "first-one");
  await switchProfile(bare.id);
  assert.equal(initialConfig.hostname, "two.example");
  const left = JSON.stringify(initialConfig);
  for (const old of ["00:1A:79:00:00:01", "ann", "first-one", "guide.xml"]) assert.ok(!left.includes(old), old);
});
