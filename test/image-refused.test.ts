// An image the relays do not give is never held against the viewer (routes/stalkerV2/playlist.ts,
// infra/webApp.ts), and a channel logo bound to be refused is not handed out (infra/imageFetch.ts).
import test from "node:test";
import assert from "node:assert/strict";
import Hapi from "@hapi/hapi";
import Inert from "@hapi/inert";
import { initialConfig } from "@/config/server";
import { isUnservable } from "@/infra/imageFetch";
import { registerWebApp } from "@/infra/webApp";
import { proxiedImageUrl } from "@/providers/portalAssets";
import { mapChannel } from "@/routes/stalkerV2/shared";
import { playlistDomainRoutes } from "@/routes/stalkerV2/playlist";
import { isBanned } from "@/services/SecurityEvents";
import { stubNames } from "./fixtures/names";

const MANY = 60; // well over the failures that ban an address

test("refused, missing and unreachable images are 404s that never ban; a bad signature still counts", async () => {
  await import("@/db/index");
  const { SecurityEvent } = await import("@/models/SecurityEvent");
  await (SecurityEvent as any).sync();
  Object.assign(initialConfig, { providerType: "xtream", hostname: "tv5.example", port: 80, https: false });
  const names = stubNames({ "tv5.example": ["1.1.1.1"], "lan5.example": ["192.168.1.9"], "cdn5.example": ["1.0.0.1"] });
  const real = globalThis.fetch;
  (globalThis as any).fetch = async (url: URL) => {
    if (url.pathname.startsWith("/down")) throw new Error("fetch failed");
    if (url.pathname.startsWith("/away")) return new Response(null, { status: 302, headers: { location: "http://lan5.example/x.png" } });
    return new Response("<html>not an image</html>");
  };
  const server = Hapi.server();
  await server.register(Inert);
  server.route(playlistDomainRoutes);
  registerWebApp(server);
  const ask = (url: string, remoteAddress: string) => server.inject({ url, remoteAddress });
  try {
    const kinds: [string, (i: number) => string][] = [
      ["198.51.100.1", (i) => proxiedImageUrl(`http://lan5.example/${i}.png`)],
      ["198.51.100.2", (i) => proxiedImageUrl(`http://cdn5.example/away${i}.png`)],
      ["198.51.100.3", (i) => proxiedImageUrl(`http://cdn5.example/page${i}.png`)],
      ["198.51.100.4", (i) => proxiedImageUrl(`http://cdn5.example/down${i}.png`)],
      ["198.51.100.5", (i) => `/api/images/away${i}.png`],
      ["198.51.100.6", (i) => `/api/images/page${i}.png`],
      ["198.51.100.7", (i) => `/api/images/down${i}.png`],
      ["198.51.100.8", (i) => `/api/imagesnone${i}`],
    ];
    for (const [ip, url] of kinds) {
      for (let i = 0; i < MANY; i++) {
        const res = await ask(url(i), ip);
        assert.equal(res.statusCode, 404, url(i));
        if (i === 0 && !url(i).includes("none")) assert.match(String(res.headers["cache-control"]), /max-age=(60|300)\b/);
      }
      assert.equal(isBanned(ip), false, url(0));
    }
    for (let i = 0; i < MANY; i++) assert.equal((await ask("/api/images/proxy?u=aHR0cDovL3g&s=bad", "198.51.100.9")).statusCode, 403);
    assert.equal(isBanned("198.51.100.9"), true);
  } finally { globalThis.fetch = real; names.restore(); }
});

test("an app of somebody signed in may ask for what this server does not have; a stranger who probes is banned", async () => {
  const { createJWT } = await import("@/auth/jwt");
  const server = Hapi.server();
  await server.register(Inert);
  registerWebApp(server);
  const ask = async (ip: string, authorization?: string) => {
    for (let i = 0; i < MANY; i++) {
      const res = await server.inject({ url: `/api/admin/channel-guides/${i}`, remoteAddress: ip, headers: authorization ? { authorization } : {} });
      assert.equal(res.statusCode, 404);
    }
    return isBanned(ip);
  };
  assert.equal(await ask("198.51.100.20", `Bearer ${createJWT({ role: "admin" } as any)}`), false);
  assert.equal(await ask("198.51.100.21", "Bearer a.b.c"), true);
  assert.equal(await ask("198.51.100.22"), true);
});

test("a logo bound to be refused is empty, without a lookup", () => {
  const names = stubNames({});
  try {
    const logoOf = (logo: string) => {
      const c: any = mapChannel({ id: "1", name: "One", cmd: "http://tv.example/1.m3u8", logo }, "http://home.example", "viewer");
      return [c.logo, c.screenshot_uri];
    };
    Object.assign(initialConfig, { providerType: "m3u", m3uUrl: "http://192.168.1.5:8080/list.m3u" });
    for (const logo of ["http://192.168.1.9/a.png", "http://127.0.0.1:3000/a.png", "http://[::1]/a.png", "http://192.168.1.5/a.png", "N/A", "data:image/png;base64,AAAA", `http://cdn.example/${"a".repeat(3000)}.png`]) {
      assert.deepEqual(logoOf(logo), ["", ""], logo.slice(0, 60));
    }
    for (const logo of ["http://192.168.1.5:8080/a.png", "http://nas.local/a.png", "https://1.1.1.1/a.png"]) {
      for (const sent of logoOf(logo)) assert.match(sent, /\/api\/images\/proxy\?u=/, logo);
    }
    assert.deepEqual(names.asked, []);
    assert.equal(isUnservable("/logos/a%20b.png"), false);
    assert.equal(isUnservable("/logos/100%.png"), true);
    assert.equal(isUnservable("/logos/../a.png"), true);
  } finally { names.restore(); }
});
