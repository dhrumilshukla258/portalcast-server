import test from "node:test";
import assert from "node:assert/strict";
import { isNotPublicAddress } from "@/infra/privateAddress";
import { liveStreamService, allowedSubpath } from "@/services/LiveStreamService";
import Hapi from "@hapi/hapi";
import { initialConfig } from "@/config/server";
import { liveRoutes } from "@/routes/streaming/live";
import { mintStreamToken, resolveStreamToken } from "@/services/StreamTokens";
import { httpClient } from "@/streaming/httpClient";
import { serverManager } from "@/serverManager";

const BASE = "http://portal.invalid/live/ch1/";
const MASTER = `#EXTM3U\n#EXT-X-MEDIA:TYPE=AUDIO,GROUP-ID="a",URI="audio.m3u8?t=1"\n#EXT-X-STREAM-INF:BANDWIDTH=1\nvideo.m3u8?t=1\n#EXT-X-STREAM-INF:BANDWIDTH=2\nhttp://cdn.portal.invalid/hd.m3u8\n`;
const MEDIA = "#EXTM3U\n#EXT-X-MEDIA-SEQUENCE:7\n#EXTINF:4,\nseg7.ts\n";

/** Runs with the provider and the network stubbed; gives every address fetched and its headers. */
async function withPortal(fn: (asked: { url: string; headers: any }[]) => Promise<void>) {
  const asked: { url: string; headers: any }[] = [];
  const get = httpClient.get, provider = serverManager.getProvider;
  (httpClient as any).get = async (url: string, config: any) => {
    asked.push({ url, headers: config?.headers ?? {} });
    if (config?.responseType) return { status: 200, data: Buffer.from("ts"), headers: { "content-type": "video/mp2t" }, config: { url } };
    return { status: 200, data: url.endsWith("master.m3u8") ? MASTER : MEDIA, headers: {}, config: { url } };
  };
  (serverManager as any).getProvider = () => ({ getChannelLink: async () => ({ js: { cmd: `${BASE}master.m3u8` } }) });
  try { await fn(asked); } finally { (httpClient as any).get = get; (serverManager as any).getProvider = provider; }
}

test("only variants of the channel are fetched", async () => {
  await withPortal(async (asked) => {
    for (const bad of ["http://127.0.0.1:3000/api/admin/users", "http://192.168.0.1/", "//evil.invalid/x.m3u8", "../../../../secret", "http://evil.invalid/video.m3u8", "file:///etc/passwd"]) {
      await liveStreamService.getPlaylist("chan-bad", "1", bad, "viewer");
    }
    // Nothing but the master and what it lists.
    const listed = new Set([`${BASE}master.m3u8`, `${BASE}audio.m3u8?t=1`, `${BASE}video.m3u8?t=1`, "http://cdn.portal.invalid/hd.m3u8"]);
    assert.ok(asked.length >= 6);
    assert.deepEqual(asked.map((a) => a.url).filter((u) => !listed.has(u)), []);
  });
});

test("the variants the provider listed still play, on another host and after a new token too", async () => {
  await withPortal(async (asked) => {
    const last = () => asked[asked.length - 1].url;
    const master = await liveStreamService.getPlaylist("chan-ok", undefined, undefined, "viewer");
    assert.equal(typeof master, "string");
    const listed = [...String(master).matchAll(/\/live\.m3u8\?t=([0-9a-f]+)&play=1/g)].map((m) => resolveStreamToken(m[1])?.variant);
    assert.deepEqual(listed, ["audio.m3u8?t=1", "video.m3u8?t=1", "http://cdn.portal.invalid/hd.m3u8"]);
    for (const [subpath, url] of [
      ["video.m3u8?t=1", `${BASE}video.m3u8?t=1`],
      ["audio.m3u8?t=1", `${BASE}audio.m3u8?t=1`],
      ["http://cdn.portal.invalid/hd.m3u8", "http://cdn.portal.invalid/hd.m3u8"],
      ["audio.m3u8?t=old", `${BASE}audio.m3u8?t=1`],
      // None asked: the first line that ends in .m3u8, as before.
      [undefined, "http://cdn.portal.invalid/hd.m3u8"],
    ] as const) {
      const out = await liveStreamService.getPlaylist("chan-ok", "1", subpath, "viewer");
      assert.match(String(out), /\/player\/.+\.ts/);
      assert.equal(last(), url);
    }
  });
});

test("a variant's link holds no name of it, stays the same, and older links play too", async () => {
  Object.assign(initialConfig, { providerType: "xtream" });
  const server = Hapi.server();
  server.route(liveRoutes);
  await withPortal(async (asked) => {
    const t = mintStreamToken("chan-links", "viewer");
    const get = async (url: string) => {
      const res = await server.inject(url);
      assert.equal(res.statusCode, 200, url);
      return res.payload;
    };
    const master = await get(`/live.m3u8?t=${t}&proxy=1`);
    assert.doesNotMatch(master, /invalid|subpath|audio\.m3u8|video\.m3u8|hd\.m3u8/);
    assert.equal(await get(`/live.m3u8?t=${t}&proxy=1`), master);

    const wanted = [`${BASE}audio.m3u8?t=1`, `${BASE}video.m3u8?t=1`, "http://cdn.portal.invalid/hd.m3u8"];
    const links = [...master.matchAll(/\/live\.m3u8\?[^"\s]+/g)].map((m) => m[0]);
    assert.equal(links.length, wanted.length);
    for (const [i, link] of links.entries()) {
      const media = await get(link);
      assert.equal(asked.at(-1)!.url, wanted[i]);
      assert.equal(await get(link), media);
      // The link's own variant, whatever is added to it.
      await get(`${link}&subpath=${encodeURIComponent("http://evil.invalid/x.m3u8")}`);
      assert.equal(asked.at(-1)!.url, wanted[i]);
    }
    for (const [subpath, url] of [["http://cdn.portal.invalid/hd.m3u8", wanted[2]], ["audio.m3u8?t=1", wanted[0]]]) {
      await get(`/live.m3u8?t=${t}&play=1&subpath=${encodeURIComponent(subpath)}`);
      assert.equal(asked.at(-1)!.url, url);
    }
    await get(`/live.m3u8?t=${t}&play=1&subpath=${encodeURIComponent("http://evil.invalid/x.m3u8")}`);
    const listed = new Set([`${BASE}master.m3u8`, ...wanted]);
    assert.deepEqual(asked.map((a) => a.url).filter((u) => !listed.has(u)), []);
  });
});

test("segment requests carry only what a provider needs", async () => {
  await withPortal(async (asked) => {
    await liveStreamService.getPlaylist("chan-headers", "1", undefined, "viewer");
    await liveStreamService.getSegmentByResourceId("chan-headers<_>7", { authorization: "Bearer x", cookie: "a=b", "x-forwarded-for": "10.0.0.9", "user-agent": "TV", range: "bytes=0-1", host: "home" }, "viewer");
    assert.deepEqual(asked[asked.length - 1].headers, { "user-agent": "TV", range: "bytes=0-1" });
  });
});

test("an unknown variant becomes the channel's own", () => {
  const record = { offered: new Set(["a/low.m3u8?k=1", "a/high.m3u8?k=1"]), subpath: "a/low.m3u8?k=1" };
  assert.equal(allowedSubpath(record, "b/high.m3u8?k=9"), "a/high.m3u8?k=1");
  assert.equal(allowedSubpath(record, "http://x.invalid/"), record.subpath);
  assert.equal(allowedSubpath({ offered: new Set(), subpath: undefined }, "http://x.invalid/a.m3u8"), undefined);
});

test("addresses that are not on the internet are told apart in every spelling", () => {
  for (const a of ["127.0.0.1", "10.1.2.3", "192.168.1.1", "172.20.0.1", "169.254.169.254", "0.0.0.0", "100.64.0.1", "224.0.0.1", "255.255.255.255", "::", "::1", "0:0:0:0:0:0:0:1", "fe80::1", "fe90::1", "fc00::1", "fd12::1", "ff02::1", "::ffff:127.0.0.1", "::ffff:7f00:1", "::ffff:192.168.1.1", "0:0:0:0:0:ffff:a00:1", "::10.0.0.1", "64:ff9b::a00:1", "2002:c0a8:101::1", "not an address", ""]) {
    assert.equal(isNotPublicAddress(a), true, a);
  }
  for (const a of ["1.1.1.1", "8.8.8.8", "172.32.0.1", "100.128.0.1", "2606:4700:4700::1111", "::ffff:8.8.8.8", "2a00:1450:4001::200e"]) {
    assert.equal(isNotPublicAddress(a), false, a);
  }
});

test("two who open a channel at once both get it, also while it is still being read", async () => {
  await withPortal(async () => {
    const [a, b] = await Promise.all(["one", "two"].map((who) => liveStreamService.getPlaylist("chan-both", undefined, undefined, who)));
    assert.equal(typeof a, "string");
    assert.equal(typeof b, "string");
  });
});
