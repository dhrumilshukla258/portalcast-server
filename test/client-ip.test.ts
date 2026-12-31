// Whose address a request counts for (infra/clientIp.ts); the same cases as rust/crates/base/src/client_ip.rs.
import { test } from "node:test";
import assert from "node:assert/strict";
import { clientIp, isTrustedProxy } from "../src/infra/clientIp";

process.env.TRUSTED_PROXIES = "private";
const from = (forwarded?: string | string[], remoteAddress = "172.18.0.2") =>
  clientIp({ info: { remoteAddress }, headers: { "x-forwarded-for": forwarded } } as any);

test("clients at home behind the proxy are told apart", () => {
  assert.equal(from("192.168.1.20"), "192.168.1.20");
  assert.equal(from("192.168.1.21, ::ffff:10.0.0.3"), "10.0.0.3", "what our own proxy wrote");
  assert.equal(from(["junk, fe80::1%eth0", "fd00::7"]), "fd00::7");
  // Always one that is trusted, so never banned.
  assert.equal(isTrustedProxy(from("192.168.1.20, 10.0.0.3")), true);
});

test("one from outside still wins, and no usable hop is the proxy", () => {
  assert.equal(from("192.168.1.20, 203.0.113.9"), "203.0.113.9");
  assert.equal(from("198.51.100.1, 203.0.113.9, 10.0.0.3"), "203.0.113.9");
  for (const nobody of [undefined, "", "junk, unknown"]) assert.equal(from(nobody), "172.18.0.2");
});

test("from anybody but a trusted proxy the header says nothing", () => {
  assert.equal(from("192.168.1.20", "203.0.113.50"), "203.0.113.50");
});
