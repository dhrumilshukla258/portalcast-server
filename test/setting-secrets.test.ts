// A stored secret goes only to the address it was entered for (config/settings.ts changeSetting). The same steps are
// in rust/src/admin_settings.rs.
import { test, before, after } from "node:test";
import assert from "node:assert/strict";
import crypto from "node:crypto";

const TOKEN = crypto.randomBytes(32).toString("hex");
process.env.PORTALCAST_FRONT_TOKEN = TOKEN;
const KEY_AGAIN = "Enter the API key again for the new address.";
const PASSWORD_AGAIN = "Enter the password again for the new address.";
const made = () => crypto.randomBytes(9).toString("hex");
const settings = () => import("../src/config/settings");

before(async () => {
  for (const name of ["JELLYFIN_URL", "JELLYFIN_API_KEY", "SMTP_HOST", "SMTP_PORT", "SMTP_PASS"]) delete process.env[name];
  const { initDB } = await import("../src/db");
  await initDB();
});
after(() => { delete process.env.SMTP_HOST; delete process.env.SMTP_PASS; });

test("a new address empties the secret, the same one does not", async () => {
  const { changeSetting, saveSetting, setting, loadSettings } = await settings();
  const put = (key: string, value: unknown, secret?: unknown) => changeSetting(key, { value, secret });
  assert.equal(await put("jellyfinUrl", "http://one.invalid"), null);
  assert.equal(await put("jellyfinApiKey", made()), null);
  for (const [to, told] of [
    ["http://one.invalid", null],
    ["http://ONE.invalid:80/films/", null],
    ["https://one.invalid", null],
    ["http://one.invalid", KEY_AGAIN],
    ["http://one.invalid:8096", KEY_AGAIN],
    ["https://one.invalid:8096", null],
    ["https://one.invalid:8920", KEY_AGAIN],
    ["https://two.invalid:8920", KEY_AGAIN],
    ["", KEY_AGAIN],
  ] as const) {
    assert.equal(await put("jellyfinUrl", to), told, to);
    await loadSettings("jellyfinApiKey"); // as it is stored
    assert.equal(setting("jellyfinApiKey") === "", told !== null, to);
    await saveSetting("jellyfinApiKey", made());
  }
  const another = made();
  assert.equal(await put("jellyfinUrl", "http://three.invalid", another), null);
  assert.equal(setting("jellyfinApiKey"), another);
  await assert.rejects(put("jellyfinUrl", "ftp://four.invalid"));
  assert.equal(setting("jellyfinApiKey"), another);
  assert.equal(await changeSetting("jellyfinUrl", null), KEY_AGAIN);
  assert.equal(setting("jellyfinApiKey"), "");
  assert.equal(await put("jellyfinUrl", "http://five.invalid"), null);

  await put("smtpHost", "mail.invalid");
  for (const [key, value, told] of [
    ["smtpHost", " Mail.invalid ", null],
    ["smtpPort", "587", null],
    ["smtpUser", "anna", null],
    ["smtpPort", 2525, PASSWORD_AGAIN],
    ["smtpHost", "other.invalid", PASSWORD_AGAIN],
  ] as const) {
    await saveSetting("smtpPass", made());
    assert.equal(await put(key, value), told, key);
    assert.equal(setting("smtpPass") === "", told !== null, key);
  }
});

test("the environment's secret stays with its address", async () => {
  const { changeSetting, resetSetting, setting } = await settings();
  for (const key of ["smtpHost", "smtpPort", "smtpPass"]) await resetSetting(key);
  process.env.SMTP_HOST = "mail.invalid";
  const own = (process.env.SMTP_PASS = made());
  assert.equal(await changeSetting("smtpHost", { value: "other.invalid" }), PASSWORD_AGAIN);
  assert.equal(setting("smtpPass"), "");
  assert.equal(await changeSetting("smtpPass", null), PASSWORD_AGAIN);
  assert.equal(setting("smtpPass"), "");
  assert.equal(await changeSetting("smtpHost", null), null);
  assert.equal(await changeSetting("smtpPass", null), null);
  assert.equal(setting("smtpPass"), own);
});

test("the route says it, and what the front door emptied is empty here", async () => {
  const Hapi = await import("@hapi/hapi");
  const { settingsRoutes } = await import("../src/routes/admin/settings");
  const { registerViewerSync } = await import("../src/infra/viewerSync");
  const { createJWT } = await import("../src/auth/jwt");
  const { SystemConfig } = await import("../src/models/SystemConfig");
  const { saveSetting, setting } = await settings();
  const server = Hapi.server();
  server.route(settingsRoutes);
  registerViewerSync(server);
  await saveSetting("jellyfinUrl", "http://one.invalid");
  await saveSetting("jellyfinApiKey", made());
  const put = async () => (await server.inject({
    method: "PUT", url: "/api/admin/settings/jellyfinUrl",
    headers: { authorization: `Bearer ${createJWT({ role: "admin" })}` }, payload: { value: "http://two.invalid" },
  })).result as any;
  const said = await put();
  assert.equal(said.notice, KEY_AGAIN);
  assert.equal(said.settings.find((s: any) => s.key === "jellyfinApiKey").isSet, false);
  assert.ok(!("notice" in (await put())));

  // The front door changed both rows and names the address.
  await saveSetting("jellyfinApiKey", made());
  await SystemConfig.upsert({ key: "setting:jellyfinUrl", value: { v: "http://three.invalid" } });
  await SystemConfig.upsert({ key: "setting:jellyfinApiKey", value: { v: "" } });
  const told = await server.inject({ method: "POST", url: "/__front/setting-saved", headers: { "x-portalcast-call": TOKEN }, payload: { key: "jellyfinUrl" } });
  assert.equal(told.statusCode, 200);
  assert.equal(setting("jellyfinUrl"), "http://three.invalid");
  assert.equal(setting("jellyfinApiKey"), "");

  // Both new: whoever looks while they are read gets both old ones or both new ones.
  const { encryptSecret } = await import("../src/auth/crypto");
  const { onSettingChange } = await settings();
  const next = made(), pairs = new Set<string>();
  const look = () => pairs.add(`${setting("jellyfinUrl")} ${setting("jellyfinApiKey")}`);
  onSettingChange(look);
  await SystemConfig.upsert({ key: "setting:jellyfinUrl", value: { v: "http://four.invalid" } });
  await SystemConfig.upsert({ key: "setting:jellyfinApiKey", value: { enc: encryptSecret(JSON.stringify(next)) } });
  let isDone = false;
  const looking = (async () => { while (!isDone) { look(); await new Promise((r) => setImmediate(r)); } })();
  await server.inject({ method: "POST", url: "/__front/setting-saved", headers: { "x-portalcast-call": TOKEN }, payload: { key: "jellyfinUrl" } });
  isDone = true;
  await looking;
  assert.deepEqual([...pairs], ["http://three.invalid ", `http://four.invalid ${next}`]);
});
