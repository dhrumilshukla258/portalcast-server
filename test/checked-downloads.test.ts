// Fetches that start outside the relays go through their check too: an M3U profile's playlist and
// guide (providers/m3u), and the address given to ffprobe and ffmpeg (streaming/finalAddress.ts).
import test from "node:test";
import assert from "node:assert/strict";
import http from "node:http";
import type { AddressInfo } from "node:net";
import zlib from "node:zlib";
import { initialConfig } from "@/config/server";
import { isAddressRefused, relayAgents } from "@/infra/upstreamGuard";
import { M3uProvider } from "@/providers/m3u/provider";
import { finalAddress } from "@/streaming/finalAddress";
import { stubNames } from "./fixtures/names";

test("playlist, guide and probe addresses", async () => {
  const names = stubNames({ "lists.example": ["127.0.0.1"], "away.example": ["127.0.0.2"] });
  const stamp = (s: number) => new Date(Date.now() + s * 1000).toISOString().replace(/[-:T]/g, "").slice(0, 14) + " +0000";
  const guide = `<tv><programme start="${stamp(-600)}" stop="${stamp(600)}" channel="one"><title>Now</title></programme></tv>`;
  const seen: string[] = [];
  let guideLink = "";
  const server = http.createServer((req, res) => {
    const url = new URL(req.url!, "http://x");
    seen.push(url.pathname);
    const to = url.searchParams.get("to");
    if (to) return void res.writeHead(302, { location: to }).end();
    if (url.pathname === "/list.m3u") return void res.end(`#EXTM3U url-tvg="${guideLink}"\n#EXTINF:-1 tvg-id="one",One\nhttp://lists.example/live/1.ts\n`);
    if (url.pathname === "/guide.xml.gz") return void res.end(zlib.gzipSync(guide));
    if (url.pathname === "/film.mkv") return void res.end(Buffer.alloc(1024 * 1024));
    res.writeHead(404).end();
  });
  await new Promise<void>((done) => server.listen(0, "127.0.0.1", done));
  const port = (server.address() as AddressInfo).port;
  const own = `http://lists.example:${port}`, away = `http://away.example:${port}`;
  const programmes = async (list: string, link: string) => {
    guideLink = link;
    Object.assign(initialConfig, { providerType: "m3u", m3uUrl: `${own}${list}`, xmltvUrl: "" });
    const provider = new M3uProvider();
    const [channel] = (await provider.getChannels()).js.data;
    assert.equal(channel?.name, "One");
    return (await provider.getEPG(channel.id)).js.map((p) => p.name);
  };
  try {
    assert.deepEqual(await programmes("/list.m3u?a=1", `${own}/r?to=/guide.xml.gz`), ["Now"]);
    assert.deepEqual(await programmes("/r?a=2&to=/list.m3u", `${own}/guide.xml.gz`), ["Now"], "the playlist after a redirect");
    seen.length = 0;
    // Refused is not "no programmes": the stored guide must not be emptied by it.
    await assert.rejects(programmes("/list.m3u?a=3", `${away}/guide.xml.gz`), /ERR_ADDRESS_REFUSED/);
    await assert.rejects(programmes("/list.m3u?a=4", `${own}/r?to=${encodeURIComponent(`${away}/guide.xml.gz`)}`), /ERR_ADDRESS_REFUSED/);
    assert.ok(!seen.includes("/guide.xml.gz"));

    assert.equal(await finalAddress(`${own}/film.mkv`), `${own}/film.mkv`);
    assert.equal(await finalAddress(`${own}/r?to=/film.mkv`), `${own}/film.mkv`);
    await assert.rejects(finalAddress(`${away}/film.mkv`), isAddressRefused);
    await assert.rejects(finalAddress(`${own}/r?to=${encodeURIComponent(`${away}/film.mkv`)}`), isAddressRefused);
  } finally {
    names.restore();
    relayAgents.httpAgent.destroy();
    server.closeAllConnections();
    server.close();
  }
});
