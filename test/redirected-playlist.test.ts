// A download's HLS playlist: its entries are beside where the list came from after redirects, with that address's query.
import test from "node:test";
import assert from "node:assert/strict";
import http from "node:http";
import type { AddressInfo } from "node:net";
import { initialConfig } from "@/config/server";
import { relayAgents } from "@/infra/upstreamGuard";
import { resolveHlsSegmentUrls } from "@/routes/stalkerV2/shared";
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
