// Mails Node asks the Rust front door for (auth/email.ts, rust/crates/accounts/src/mail.rs), and the setting the first
// set-up saves there (infra/viewerSync.ts).
import { test, before, after } from "node:test";
import assert from "node:assert/strict";
import crypto from "node:crypto";
import http from "node:http";
import type { AddressInfo } from "node:net";

const TOKEN = crypto.randomBytes(32).toString("hex");
const asked: { path: string; body: any }[] = [];
let answer: unknown = { ok: true };
const frontDoor = http.createServer((req, res) => {
  let text = "";
  req.on("data", (c) => (text += c));
  req.on("end", () => {
    asked.push({ path: `${req.method} ${req.url}`, body: text ? JSON.parse(text) : null });
    res.writeHead(200, { "content-type": "application/json" }).end(JSON.stringify(answer));
  });
});

before(async () => {
  await new Promise<void>((resolve) => frontDoor.listen(0, "127.0.0.1", resolve));
  process.env.PORTALCAST_FRONT_TOKEN = TOKEN;
  process.env.PORTALCAST_CONTROL_PORT = String((frontDoor.address() as AddressInfo).port);
  delete process.env.PORTALCAST_CONTROL_SOCKET;
  delete process.env.RUST_LEAVE;
  delete process.env.ADMIN_EMAIL;
  const { initDB } = await import("../src/db");
  await initDB();
});
after(() => { frontDoor.closeAllConnections(); frontDoor.close(); });

test("the mails to an approved person and to the admin go through the front door", async () => {
  const { sendUserApprovedEmail, sendAdminApprovalRequest } = await import("../src/auth/email");
  await sendUserApprovedEmail("Anna", "anna@example.com");
  await sendAdminApprovalRequest("Ben", "ben@example.com");
  assert.deepEqual(asked.splice(0), [
    { path: "POST /mail/send", body: { kind: "approved", name: "Anna", email: "anna@example.com" } },
    { path: "POST /mail/send", body: { kind: "approval", name: "Ben", email: "ben@example.com" } },
  ]);
});

test("the test mail says what the mail server said", async () => {
  const Hapi = await import("@hapi/hapi");
  const { settingsRoutes } = await import("../src/routes/admin/settings");
  const { createJWT } = await import("../src/auth/jwt");
  const server = Hapi.server();
  server.route(settingsRoutes.filter((r) => r.path === "/api/admin/settings/test-email"));
  const headers = { authorization: `Bearer ${createJWT({ role: "admin" })}` };
  const send = () => server.inject({ method: "POST", url: "/api/admin/settings/test-email", headers, payload: { to: "a@example.com" } });
  assert.equal((await send()).statusCode, 200);
  assert.deepEqual(asked.splice(0), [{ path: "POST /mail/send", body: { kind: "test", to: "a@example.com" } }]);
  answer = { ok: false, error: "the sign-in was refused: 535 no" };
  const refused = await send();
  assert.equal(refused.statusCode, 502);
  assert.match(refused.payload, /535 no/);
});

test("a setting the front door saved counts here at once", async () => {
  const Hapi = await import("@hapi/hapi");
  const { registerViewerSync } = await import("../src/infra/viewerSync");
  const { setting } = await import("../src/config/settings");
  const { SystemConfig } = await import("../src/models/SystemConfig");
  const server = Hapi.server();
  registerViewerSync(server);
  const say = (key: string, token: string) =>
    server.inject({ method: "POST", url: "/__front/setting-saved", headers: { "x-portalcast-call": token }, payload: { key } });
  await SystemConfig.create({ key: "setting:adminEmail", value: { v: "boss@example.com" } } as any);
  assert.equal(setting("adminEmail"), "");
  assert.equal((await say("adminEmail", "wrong")).statusCode, 404);
  assert.equal((await say("no-such-setting", TOKEN)).statusCode, 400);
  assert.equal(setting("adminEmail"), "");
  assert.equal((await say("adminEmail", TOKEN)).statusCode, 200);
  assert.equal(setting("adminEmail"), "boss@example.com");
});
