// Behind the Rust front door (infra/frontDoor.ts): the client address it names is believed only
// from its own side of the socket with this start's token, and its headers never reach a route.
import { test } from "node:test";
import assert from "node:assert/strict";
import type { IncomingMessage } from "http";

const TOKEN = "a".repeat(64);
process.env.PORTALCAST_FRONT_TOKEN = TOKEN;
// Required after the token is set: the module reads it once when it loads.
const { frontDoorPeer, frontDoorRequest, behindFrontDoor } = require("../src/infra/frontDoor") as typeof import("../src/infra/frontDoor");

function req(headers: Record<string, string>, remoteAddress: string | undefined): IncomingMessage {
  return { headers: { ...headers }, socket: { remoteAddress } } as unknown as IncomingMessage;
}

test("the token turns the front door on", () => {
  assert.equal(behindFrontDoor, true);
});

test("the front door's peer is believed over its socket or loopback, with the token", () => {
  for (const remote of [undefined, "127.0.0.1", "::1", "::ffff:127.0.0.1"]) {
    const r = req({ "x-portalcast-front": TOKEN, "x-portalcast-peer": "203.0.113.9" }, remote);
    assert.equal(frontDoorPeer(r), "203.0.113.9", String(remote));
    assert.equal(r.headers["x-portalcast-front"], undefined);
    assert.equal(r.headers["x-portalcast-peer"], undefined);
  }
});

test("a wrong token, another host or a malformed address is not believed", () => {
  assert.equal(frontDoorPeer(req({ "x-portalcast-front": "b".repeat(64), "x-portalcast-peer": "203.0.113.9" }, undefined)), null);
  assert.equal(frontDoorPeer(req({ "x-portalcast-front": "short", "x-portalcast-peer": "203.0.113.9" }, undefined)), null);
  assert.equal(frontDoorPeer(req({ "x-portalcast-front": TOKEN, "x-portalcast-peer": "203.0.113.9" }, "192.168.1.5")), null);
  assert.equal(frontDoorPeer(req({ "x-portalcast-front": TOKEN, "x-portalcast-peer": "not-an-ip" }, undefined)), null);
  assert.equal(frontDoorPeer(req({ "x-portalcast-peer": "203.0.113.9" }, undefined)), null);
});

test("the headers are dropped even when not believed", () => {
  const r = req({ "x-portalcast-front": "forged", "x-portalcast-peer": "10.0.0.1" }, "192.168.1.5");
  frontDoorPeer(r);
  assert.equal(r.headers["x-portalcast-front"], undefined);
  assert.equal(r.headers["x-portalcast-peer"], undefined);
});

test("the gate's decision is read only with the token, and only known decisions", () => {
  const gated = (gate: string, token = TOKEN) => frontDoorRequest(req({ "x-portalcast-front": token, "x-portalcast-peer": "203.0.113.9", "x-portalcast-gate": gate }, undefined));
  assert.deepEqual(gated("banned"), { peer: "203.0.113.9", gate: "banned", access: null });
  assert.deepEqual(gated("suspicious"), { peer: "203.0.113.9", gate: "suspicious", access: null });
  assert.deepEqual(gated("throttled"), { peer: "203.0.113.9", gate: "throttled", access: null });
  assert.deepEqual(gated("whatever"), { peer: "203.0.113.9", gate: null, access: null });
  assert.equal(gated("banned", "b".repeat(64)), null);
  const r = req({ "x-portalcast-gate": "banned" }, "192.168.1.5");
  assert.equal(frontDoorRequest(r), null);
  assert.equal(r.headers["x-portalcast-gate"], undefined);
});

test("the route gate's decision is read only with the token; the role is decoded", () => {
  const seen = (headers: Record<string, string>, token = TOKEN) =>
    frontDoorRequest(req({ "x-portalcast-front": token, "x-portalcast-peer": "203.0.113.9", ...headers }, undefined));
  assert.deepEqual(seen({ "x-portalcast-access": "allowed", "x-portalcast-role": "ad%20min" })?.access, { access: "allowed", role: "ad min" });
  assert.deepEqual(seen({ "x-portalcast-access": "forbidden", "x-portalcast-role": "admin" })?.access, { access: "forbidden", role: undefined });
  assert.equal(seen({ "x-portalcast-access": "whatever" })?.access, null);
  assert.equal(seen({})?.access, null);
  assert.equal(seen({ "x-portalcast-access": "allowed" }, "b".repeat(64)), null);
  const r = req({ "x-portalcast-access": "allowed", "x-portalcast-role": "admin" }, "192.168.1.5");
  assert.equal(frontDoorRequest(r), null);
  assert.equal(r.headers["x-portalcast-access"], undefined);
  assert.equal(r.headers["x-portalcast-role"], undefined);
});
