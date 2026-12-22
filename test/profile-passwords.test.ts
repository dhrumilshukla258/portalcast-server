// Provider profiles in the admin page: passwords go out as a placeholder and come back kept
// (config/providerSecrets.ts, routes/account/profiles.ts).
import test from "node:test";
import assert from "node:assert/strict";
import { randomBytes } from "node:crypto";
import { hasPlaceholder, maskConfig, unmaskConfig, PASSWORD_PLACEHOLDER as MASK } from "@/config/providerSecrets";

const secret = () => randomBytes(6).toString("hex");

test("the password inside a link is masked, and kept when it comes back", () => {
  const [a, b] = [secret(), secret()];
  const config: any = { m3uUrl: `http://tv.example/get.php?username=ann&password=${a}&type=m3u_plus`, xmltvUrl: `http://ann:${b}@tv.example/guide.xml` };
  const seen: any = maskConfig(config);
  assert.equal(seen.m3uUrl, `http://tv.example/get.php?username=ann&password=${MASK}&type=m3u_plus`);
  assert.equal(seen.xmltvUrl, `http://ann:${MASK}@tv.example/guide.xml`);
  assert.deepEqual(unmaskConfig(seen, config), config);
  assert.equal(unmaskConfig({ m3uUrl: seen.m3uUrl.replace("m3u_plus", "m3u") }, config).m3uUrl, config.m3uUrl.replace("m3u_plus", "m3u"));
  assert.equal(unmaskConfig({ m3uUrl: "http://new.example/a?password=typed" }, config).m3uUrl, "http://new.example/a?password=typed");
  assert.equal((maskConfig({ m3uUrl: "http://tv.example/list.m3u" } as any) as any).m3uUrl, "http://tv.example/list.m3u");
});

test("a masked link in the other field gets the stored password; a path is masked when it is one", () => {
  const [a, b] = [secret(), secret()];
  const list = `http://tv.example/get.php?username=ann&password=${a}`;
  // Only the playlist link has a password; its masked form pasted into the guide field.
  const seen: any = maskConfig({ m3uUrl: list, xmltvUrl: "" } as any);
  const saved = unmaskConfig({ m3uUrl: seen.m3uUrl, xmltvUrl: seen.m3uUrl.replace("get.php", "xmltv.php") }, { m3uUrl: list, xmltvUrl: "" } as any);
  assert.deepEqual(saved, { m3uUrl: list, xmltvUrl: list.replace("get.php", "xmltv.php") });
  assert.equal(hasPlaceholder(saved), false);
  assert.equal(hasPlaceholder(unmaskConfig({ m3uUrl: seen.m3uUrl }, { m3uUrl: "http://tv.example/a.m3u" } as any)), true);

  const paths: any = { password: b, m3uUrl: `http://tv.example/get/ann/${b}/tv.m3u`, xmltvUrl: `http://tv.example/live/ann/${b}` };
  const masked: any = maskConfig(paths);
  assert.equal(masked.m3uUrl, `http://tv.example/get/ann/${MASK}/tv.m3u`);
  assert.equal(masked.xmltvUrl, `http://tv.example/live/ann/${MASK}`);
  assert.deepEqual(unmaskConfig(masked, paths), paths);
  // Known from the other link instead of a field of its own.
  assert.equal((maskConfig({ m3uUrl: list, xmltvUrl: `http://tv.example/guide/ann/${a}` } as any) as any).xmltvUrl, `http://tv.example/guide/ann/${MASK}`);
});

test("saving and copying a profile keep its password, and no answer holds it", async () => {
  await import("@/db/index");
  const { ConfigProfile } = await import("@/models/ConfigProfile");
  await (ConfigProfile as any).sync();
  const { createJWT } = await import("@/auth/jwt");
  const { profileRoutes } = await import("@/routes/account/profiles");
  const Hapi = await import("@hapi/hapi");
  const server = Hapi.server();
  server.route(profileRoutes);
  const [active, other] = [secret(), secret()];
  const base = { hostname: "tv.example", port: 80, contextPath: "", mac: "", providerType: "xtream", username: "ann" };
  await ConfigProfile.create({ name: "Active", config: { ...base, password: active }, isActive: true, isEnabled: true } as any);
  const row = await ConfigProfile.create({ name: "Other", config: { ...base, username: "ben", password: other }, isActive: false, isEnabled: true } as any);

  const call = async (method: string, url: string, payload?: any) => {
    const res = await server.inject({ method, url, payload, headers: { authorization: `Bearer ${createJWT({ role: "admin" } as any)}` } });
    assert.ok(res.statusCode < 300, res.payload);
    assert.ok(!res.payload.includes(active) && !res.payload.includes(other), "no password in the answer");
    return res.result as any;
  };
  const stored = async (name: string) => (await ConfigProfile.findOne({ where: { name } }))!.config;

  const seen = JSON.parse(JSON.stringify(await call("GET", `/api/profiles/${row.id}`)));
  assert.equal(seen.config.password, MASK);
  await call("PUT", `/api/profiles/${row.id}`, { config: { ...seen.config, port: 8080 } });
  assert.equal((await stored("Other")).password, other);
  assert.equal((await stored("Other")).port, 8080);

  await call("POST", "/api/profiles", { name: "Other (Copy)", config: { ...seen.config, port: 8080 } });
  assert.equal((await stored("Other (Copy)")).password, other);
  await call("POST", "/api/profiles", { name: "New", config: { ...base, username: "someone", password: MASK } });
  assert.equal((await stored("New")).password, active);

  // A hidden password nobody stored is refused, not saved as asterisks.
  const hidden = { ...base, providerType: "m3u", m3uUrl: `http://tv.example/get.php?password=${MASK}` };
  for (const [method, url] of [["POST", "/api/profiles"], ["PUT", `/api/profiles/${row.id}`]]) {
    const res = await server.inject({ method, url, payload: { name: "Hidden", config: hidden }, headers: { authorization: `Bearer ${createJWT({ role: "admin" } as any)}` } });
    assert.equal(res.statusCode, 400, res.payload);
  }
  assert.equal(await ConfigProfile.count({ where: { name: "Hidden" } }), 0);
});
