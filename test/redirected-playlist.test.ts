// A download's HLS playlist: its entries are beside where the list came from after redirects, with that address's query.
import test from "node:test";
import assert from "node:assert/strict";
import http from "node:http";
import type { AddressInfo } from "node:net";
import { initialConfig } from "@/config/server";
import { relayAgents } from "@/infra/upstreamGuard";
import { fileRequest, resolveHlsSegmentUrls, streamHlsSegments } from "@/routes/stalkerV2/shared";
import { stubNames } from "./fixtures/names";

test("entries of a redirected playlist", async () => {
  const names = stubNames({ "lists.example": ["127.0.0.1"] });
  const server = http.createServer((req, res) => {
    const url = new URL(req.url!, "http://x");
    const to = url.searchParams.get("to");
    if (to) return void res.writeHead(302, { location: to }).end();
    res.end("#EXTM3U\n#EXTINF:6,\ns1.ts\n");
  });
  await new Promise<void>((done) => server.listen(0, "127.0.0.1", done));
  const own = `http://lists.example:${(server.address() as AddressInfo).port}`;
  Object.assign(initialConfig, { providerType: "m3u", m3uUrl: `${own}/list.m3u` });
  const entries = (path: string, params = {}) => resolveHlsSegmentUrls(`${own}${path}`, {}, params);
  try {
    assert.deepEqual(await entries("/hls/a.m3u8?token=1", { more: 2 }), [`${own}/hls/s1.ts?token=1`], "not redirected: as asked for");
    assert.deepEqual(await entries("/hls/a.m3u8?to=/x/b.m3u8"), [`${own}/x/s1.ts`]);
    assert.deepEqual(await entries("/hls/a.m3u8?to=/hls/a.m3u8%3Ftoken%3D3"), [`${own}/hls/s1.ts?token=3`], "only the query is new");
  } finally {
    names.restore();
    relayAgents.httpAgent.destroy();
    server.closeAllConnections();
    server.close();
  }
});

test("the portal's session and a playlist's query stay with their host", async () => {
  // Both on this machine: an address of the provider's own is allowed under another name.
  const names = stubNames({ "portal.example": ["127.0.0.1"], "cdn.example": ["127.0.0.1"] });
  const heard: Record<string, string> = {};
  let port = 0;
  const server = http.createServer((req, res) => {
    const url = new URL(req.url!, "http://x");
    heard[req.headers.host!.split(":")[0] + url.pathname] = `${url.search} ${JSON.stringify(req.headers)}`;
    if (url.pathname === "/moved.ts") return void res.writeHead(302, { location: `http://cdn.example:${port}/there.ts` }).end();
    if (url.pathname === "/loop.m3u8") return void res.end("loop.m3u8\n");
    if (url.pathname === "/large.m3u8") return void res.end("#".repeat(9 * 1024 * 1024));
    if (url.pathname.endsWith(".m3u8")) return void res.end(`own.ts\nmoved.ts\nhttp://cdn.example:${port}/other.ts\n`);
    res.end("x");
  });
  await new Promise<void>((done) => server.listen(0, "127.0.0.1", done));
  port = (server.address() as AddressInfo).port;
  const own = `http://portal.example:${port}`;
  Object.assign(initialConfig, { providerType: "stalker", hostname: "portal.example", port, https: false });
  const headers = { "User-Agent": "MAG", Accept: "*/*", SN: "serial-1", Cookie: "mac=serial-1", "X-User-Agent": "serial-1", Authorization: "Bearer serial-1" };
  const params = { mac: "serial-1" };
  try {
    const segments = await resolveHlsSegmentUrls(`${own}/list.m3u8?key=9`, headers, params);
    assert.deepEqual(segments, [`${own}/own.ts?key=9`, `${own}/moved.ts?key=9`, `http://cdn.example:${port}/other.ts`]);
    let film = "";
    for await (const piece of streamHlsSegments(segments, headers, params)) film += piece;
    assert.equal(film, "xxx");
    for (const at of ["portal.example/list.m3u8", "portal.example/own.ts", "portal.example/moved.ts"]) assert.match(heard[at], /mac=serial-1.*"sn":"serial-1"/, at);
    for (const at of ["cdn.example/there.ts", "cdn.example/other.ts"]) {
      assert.match(heard[at], /"user-agent":"MAG"/, at);
      assert.doesNotMatch(heard[at], /serial-1/, at);
    }
    await assert.rejects(resolveHlsSegmentUrls(`${own}/loop.m3u8`, headers, params), /without end/);
    await assert.rejects(resolveHlsSegmentUrls(`${own}/large.m3u8`, headers, params), /maxContentLength/);
  } finally {
    names.restore();
    relayAgents.httpAgent.destroy();
    server.closeAllConnections();
    server.close();
  }
});

test("behind an outbound proxy a redirect is judged by where it leads, and the proxy keeps its own headers", () => {
  Object.assign(initialConfig, { providerType: "stalker", hostname: "portal.example", port: 80, https: false });
  const session = { SN: "serial-1", Cookie: "mac=serial-1" };
  const after = (from: string, href: string) => {
    // As axios leaves it for the next request through a proxy.
    const next = { href, hostname: "proxy.example", protocol: "http:", headers: { ...session, Accept: "*/*", host: new URL(href).host, "Proxy-Authorization": "Basic x" } };
    fileRequest(from, session).beforeRedirect(next);
    return Object.keys(next.headers).sort();
  };
  const all = ["Accept", "Cookie", "Proxy-Authorization", "SN", "host"], open = ["Accept", "Proxy-Authorization", "host"];
  assert.deepEqual(after("http://portal.example/a", "http://portal.example/b"), all);
  assert.deepEqual(after("http://portal.example/a", "http://cdn.example/b"), open);
  assert.deepEqual(after("https://portal.example/a", "http://portal.example/b"), open);
});
