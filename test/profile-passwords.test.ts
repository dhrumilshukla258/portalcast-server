// Provider profiles in the admin page: passwords go out as a placeholder and come back kept
// (config/providerSecrets.ts, routes/account/profiles.ts).
import test from "node:test";
import assert from "node:assert/strict";
import { randomBytes } from "node:crypto";
import { hasPlaceholder, maskConfig, restoreConfig, restorePart, PASSWORD_PLACEHOLDER as MASK } from "@/config/providerSecrets";

const secret = () => randomBytes(6).toString("hex");
const unmaskConfig = (incoming: any, existing: any) => restoreConfig(incoming, existing).config;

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
  await call("PUT", `/api/profiles/${row.id}`, { config: { ...seen.config, contextPath: "c" } });
  assert.equal((await stored("Other")).password, other);
  assert.equal((await stored("Other")).contextPath, "c");

  await call("POST", "/api/profiles", { name: "Other (Copy)", config: { ...seen.config, contextPath: "c" } });
  assert.equal((await stored("Other (Copy)")).password, other);
  await call("POST", "/api/profiles", { name: "New", config: { ...base, username: "someone", password: MASK } });
  assert.equal((await stored("New")).password, active);

  // A stored password does not go to a new address, in a change or in a new profile.
  for (const [method, url] of [["POST", "/api/profiles"], ["PUT", `/api/profiles/${row.id}`]]) {
    const payload = { name: "Moved", config: { ...seen.config, hostname: "new.example" } };
    const res = await server.inject({ method, url, payload, headers: { authorization: `Bearer ${createJWT({ role: "admin" } as any)}` } });
    assert.equal(res.statusCode, 400, res.payload);
    assert.equal((res.result as any).error, "Enter the password again for the new address.");
  }
  assert.equal((await stored("Other")).hostname, "tv.example");

  // A hidden password nobody stored is refused, not saved as asterisks.
  const hidden = { ...base, providerType: "m3u", m3uUrl: `http://tv.example/get.php?password=${MASK}` };
  for (const [method, url] of [["POST", "/api/profiles"], ["PUT", `/api/profiles/${row.id}`]]) {
    const res = await server.inject({ method, url, payload: { name: "Hidden", config: hidden }, headers: { authorization: `Bearer ${createJWT({ role: "admin" } as any)}` } });
    assert.equal(res.statusCode, 400, res.payload);
  }
  assert.equal(await ConfigProfile.count({ where: { name: "Hidden" } }), 0);

  // A deleted profile takes the marks of its due guides along, not those of another.
  const { sequelize } = await import("@/db");
  await sequelize.sync();
  for (const key of [`epg_due_${row.id}_7`, `epg_due_${row.id}0_7`]) {
    await sequelize.query("INSERT INTO system_config (key, value, createdAt, updatedAt) VALUES (?, 'true', '', '')", { replacements: [key] });
  }
  await call("DELETE", `/api/profiles/${row.id}`);
  const [left] = await sequelize.query("SELECT key FROM system_config WHERE key LIKE 'epg!_due!_%' ESCAPE '!'");
  assert.deepEqual(left, [{ key: `epg_due_${row.id}0_7` }]);
});

const PASSWORD_AGAIN = "Enter the password again for the new address.";
const MAC_AGAIN = "Enter the MAC address again for the new address.";

test("a stored password stays with its server; http may become https", () => {
  const password = secret();
  const stored: any = { providerType: "xtream", hostname: "tv.example", port: 80, username: "ann", password };
  const seen: any = maskConfig(stored);
  for (const change of [{ hostname: "new.example" }, { port: 81 }, { https: true, port: 8443 }, { port: "80@new.example" }]) {
    assert.equal(restoreConfig({ ...seen, ...change }, stored).why, PASSWORD_AGAIN, JSON.stringify(change));
    assert.equal(restorePart(change, stored).why, PASSWORD_AGAIN, "also when only the change is sent");
  }
  assert.equal(restoreConfig({ ...seen, https: false }, { ...stored, https: true }).why, PASSWORD_AGAIN);
  for (const change of [{ hostname: "TV.example." , port: "80" }, { https: true }, { https: true, port: 443 }, { contextPath: "c" }]) {
    assert.deepEqual(restoreConfig({ ...seen, ...change }, stored), { config: { ...stored, ...change }, why: null });
  }
  assert.equal(restoreConfig({ ...seen, hostname: "new.example", password: "typed" }, stored).why, null);
});

test("a portal's MAC stays with its server unless it is typed; a password it does not use is emptied", () => {
  const mac = "00:1A:79:0A:0B:4F";
  const stored: any = { hostname: "tv.example", port: 80, mac, password: secret() };
  assert.equal(restorePart({ hostname: "new.example" }, stored).why, MAC_AGAIN);
  assert.equal(restoreConfig({ ...stored, hostname: "new.example", mac: "00:1A:79:••:••:4F" }, stored).why, MAC_AGAIN);
  assert.equal(restorePart({ mac: "00:1A:79:••:••:4F" }, stored).config.mac, mac);
  assert.ok(restorePart({ mac: "00:1A:79:••:••:4E" }, stored).why);
  const moved = restoreConfig({ ...(maskConfig(stored) as any), hostname: "new.example" }, stored);
  assert.deepEqual([moved.why, moved.config.mac, moved.config.password], [null, mac, ""]);
});

test("a link's password comes back only at its place and for the link's own server", () => {
  const password = secret();
  const stored: any = { providerType: "m3u", m3uUrl: `http://tv.example/get.php?username=ann&password=${password}`, xmltvUrl: `http://tv.example/x/${password}/g.xml` };
  const seen: any = maskConfig(stored);
  for (const m3uUrl of [`http://tv.example/${MASK}`, `http://tv.example/y/${MASK}/g.xml`, `http://ann:${MASK}@tv.example/get.php`, `http://tv.example/get.php?pass=${MASK}`]) {
    const { config, why } = restoreConfig({ ...seen, m3uUrl }, stored);
    assert.ok(why && why !== PASSWORD_AGAIN, m3uUrl);
    assert.ok(!config.m3uUrl.includes(password), m3uUrl);
  }
  for (const m3uUrl of [`http://new.example/get.php?password=${MASK}`, `http://tv.example:81/get.php?password=${MASK}`, `http://tv.example@new.example/get.php?password=${MASK}`]) {
    const { config, why } = restoreConfig({ ...seen, m3uUrl }, stored);
    assert.equal(why, PASSWORD_AGAIN, m3uUrl);
    assert.ok(!config.m3uUrl.includes(password), m3uUrl);
  }
  assert.deepEqual(restoreConfig({ ...seen, m3uUrl: `https://tv.example/get.php?password=${MASK}` }, stored), { config: { ...stored, m3uUrl: `https://tv.example/get.php?password=${password}` }, why: null });
  // The path's was known by the other link, which goes: it would be shown.
  assert.ok(restoreConfig({ ...seen, m3uUrl: "http://tv.example/open.m3u" }, stored).why);
});
