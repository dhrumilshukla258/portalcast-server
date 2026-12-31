// Fetching an image for the image relays (infra/imageFetch.ts).
import test from "node:test";
import assert from "node:assert/strict";
import { initialConfig } from "@/config/server";
import { fetchImage, ForbiddenHostError, ForbiddenRedirectError, isProviderImage, MAX_IMAGE_BYTES, readImageBody } from "@/infra/imageFetch";
import http from "node:http";
import type { AddressInfo } from "node:net";
import { allowedAddresses, forgetPublicNames, isProviderHost } from "@/infra/upstreamGuard";
import { stubNames } from "./fixtures/names";

const PNG = Buffer.concat([Buffer.from([0x89, 0x50, 0x4e, 0x47, 0x0d, 0x0a, 0x1a, 0x0a]), Buffer.alloc(16)]);
const NAMES = { "portal.example": ["192.168.1.5"], "cdn.example": ["1.1.1.1"], "lan.example": ["192.168.1.9"] };

/** Runs with `pages` as the network: a string is a redirect, bytes are an answer. */
async function withPages(pages: Record<string, string | Buffer>, fn: (asked: string[]) => Promise<void>) {
  const real = globalThis.fetch;
  const names = stubNames(NAMES);
  const asked: string[] = [];
  (globalThis as any).fetch = async (url: URL, init: any) => {
    assert.equal(init.redirect, "manual");
    asked.push(String(url));
    const page = pages[String(url)];
    if (page === undefined) return new Response("", { status: 404 });
    return typeof page === "string" ? new Response(null, { status: 302, headers: { location: page } }) : new Response(new Uint8Array(page));
  };
  Object.assign(initialConfig, { providerType: "stalker", hostname: "portal.example", port: 80, https: false });
  try { await fn(asked); } finally { globalThis.fetch = real; names.restore(); }
}
const relay = (url: string) => fetchImage(url, { hops: 3, trusts: (u) => isProviderHost(u.hostname) });

test("the portal's own redirects, and public ones, are followed", async () => {
  await withPages({
    "http://portal.example/a.png": "/b.png",
    "http://portal.example/b.png": "https://portal.example/c.png",
    "https://portal.example/c.png": "http://cdn.example/d.png",
    "http://cdn.example/d.png": PNG,
  }, async (asked) => {
    const got = await relay("http://portal.example/a.png");
    assert.equal(got.image?.kind, "png");
    assert.equal(asked.length, 4);
  });
});

test("other addresses, other schemes and a fourth redirect are not", async () => {
  await withPages({
    "http://portal.example/lan.png": "http://lan.example/x.png",
    "http://portal.example/self.png": "http://127.0.0.1/x.png",
    "http://portal.example/file.png": "file:///x.png",
    "http://portal.example/loop.png": "/loop.png",
    "http://lan.example/x.png": PNG,
    "http://127.0.0.1/x.png": PNG,
  }, async (asked) => {
    await assert.rejects(relay("http://portal.example/lan.png"), ForbiddenHostError);
    await assert.rejects(relay("http://portal.example/self.png"), ForbiddenHostError);
    await assert.rejects(relay("http://portal.example/file.png"), ForbiddenRedirectError);
    assert.equal(asked.length, 3);
    assert.deepEqual(await relay("http://portal.example/loop.png"), { status: 302, ok: false, image: null });
    assert.equal(asked.length, 7);
  });
});

test("an image file on the provider itself counts as the provider's", () => {
  Object.assign(initialConfig, { providerType: "xtream", hostname: "192.168.1.5", port: 8080, https: false });
  assert.equal(isProviderImage(new URL("http://192.168.1.5:8080/images/1.png")), true);
  for (const u of ["http://192.168.1.5/images/1.png", "http://192.168.1.5:8080/api", "http://192.168.1.5:8080/1.png?a=b", "http://192.168.1.6:8080/1.png"]) {
    assert.equal(isProviderImage(new URL(u)), false, u);
  }
});

test("reading stops at the size cap", async () => {
  const MB = 1024 * 1024;
  let sent = 0, stopped = false;
  const endless = new ReadableStream({
    pull(c) { sent += MB; c.enqueue(new Uint8Array(MB)); },
    cancel() { stopped = true; },
  });
  assert.equal(await readImageBody(new Response(endless)), null);
  assert.ok(stopped);
  assert.ok(sent <= MAX_IMAGE_BYTES + 3 * MB, String(sent));
  assert.equal(await readImageBody(new Response(new Uint8Array(PNG), { headers: { "content-length": String(MAX_IMAGE_BYTES + 1) } })), null);
  assert.equal((await readImageBody(new Response(new Uint8Array(PNG))))?.buf.length, PNG.length);
  assert.equal(await readImageBody(new Response("<html>")), null);
});

test("the provider's name, once it was public, brings no image from this machine until an admin saves it", async () => {
  const server = http.createServer((_req, res) => void res.setHeader("connection", "close").end(PNG));
  await new Promise<void>((done) => server.listen(0, "127.0.0.1", done));
  const port = (server.address() as AddressInfo).port;
  Object.assign(initialConfig, { providerType: "stalker", hostname: "moved.example", port, https: false });
  const now = Date.now;
  let names = stubNames({ "moved.example": ["93.184.216.34"] });
  const image = () => relay(`http://moved.example:${port}/a.png`);
  try {
    await allowedAddresses("moved.example");
    names.restore();
    names = stubNames({ "moved.example": ["127.0.0.1"] });
    // As after the 30 s an answer is kept.
    Date.now = () => now() + 60_000;
    await assert.rejects(image(), ForbiddenHostError);
    forgetPublicNames({ hostname: "Moved.example" });
    assert.equal((await image()).image?.kind, "png");
  } finally {
    Date.now = now;
    names.restore();
    server.closeAllConnections();
    server.close();
  }
});
