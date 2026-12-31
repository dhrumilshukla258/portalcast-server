// What is stored of hostile requests (services/SecurityEvents.ts); rust/crates/net/src/security.rs does the same.
import { test } from "node:test";
import assert from "node:assert/strict";
import { isBanned, record } from "../src/services/SecurityEvents";

test("a flood has one row a minute for each address and reason, and is still banned", async () => {
  await import("../src/db/index");
  const { SecurityEvent } = await import("../src/models/SecurityEvent");
  await (SecurityEvent as any).sync();
  for (let i = 0; i < 100; i++) {
    for (const ip of ["203.0.113.71", "203.0.113.72"]) {
      record({ kind: "suspicious_request", ip, path: `/${"a".repeat(5000)}`, detail: `url length ${5001 + i}` });
      record({ kind: "suspicious_request", ip, path: "/wp-login.php", detail: "scanner path" });
    }
  }
  assert.equal(isBanned("203.0.113.71"), true);
  for (let i = 0; i < 2000; i++) record({ kind: "login_failed", ip: `198.51.100.${i % 250}`, path: "/api/auth/login" });
  // Written every 2 s.
  let rows: any[] = [];
  for (let i = 0; i < 50 && !rows.length; i++) {
    await new Promise((done) => setTimeout(done, 100));
    rows = await SecurityEvent.findAll({ raw: true });
  }
  assert.equal(rows.length, 1000, "no more wait for one write");
  const hostile = rows.filter((row) => row.kind === "suspicious_request");
  assert.equal(hostile.length, 4);
  assert.equal(Math.max(...hostile.map((row) => row.path.length)), 300);
});
