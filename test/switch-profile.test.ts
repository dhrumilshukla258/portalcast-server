// Which provider profile is active (config/server.ts switchProfile): one, also when it was the active one already.
import test from "node:test";
import assert from "node:assert/strict";

test("one profile is active after a switch, also to the one that already is", async () => {
  await import("@/db/index");
  const { ConfigProfile } = await import("@/models/ConfigProfile");
  const { Token } = await import("@/models/Token");
  const { SystemConfig } = await import("@/models/SystemConfig");
  for (const model of [ConfigProfile, Token, SystemConfig] as any[]) await model.sync();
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
