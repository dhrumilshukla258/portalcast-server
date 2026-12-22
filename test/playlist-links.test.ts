// Addresses inside playlists become links on this server (streaming/playlistLinks.ts), on both
// live paths and in the generic relay; keys keep working through it.
import test from "node:test";
import assert from "node:assert/strict";
import { randomBytes } from "node:crypto";
import { Readable } from "node:stream";
import axios from "axios";
import Hapi from "@hapi/hapi";
import { initialConfig } from "@/config/server";
import { suspiciousRequestReason } from "@/infra/requestHygiene";
import { stalkerApi } from "@/providers/stalker";
import { liveRoutes } from "@/routes/streaming/live";
import { proxy } from "@/routes/streaming/proxy";
import { liveStreamService } from "@/services/LiveStreamService";
import { mintStreamToken, resolveStreamToken } from "@/services/StreamTokens";
import { streamTracker } from "@/services/StreamTracker";
import { serverManager } from "@/serverManager";
import { httpClient } from "@/streaming/httpClient";

const BASE = "http://portal.invalid/live/ch/";
const MEDIA = [
  "#EXTM3U", "#EXT-X-MEDIA-SEQUENCE:7",
  '#EXT-X-KEY:METHOD=AES-128,URI="http://keys.invalid/k?id=1",IV=0x01',
  '#EXT-X-KEY:METHOD=SAMPLE-AES,URI="data:text/plain;base64,AAAA",KEYFORMAT="x"',
  '#EXT-X-MAP:URI="init.mp4"',
  "#EXTINF:4,", "seg7.ts", "",
].join("\n");
const MASTER = [
  "#EXTM3U",
  '#EXT-X-MEDIA:TYPE=AUDIO,GROUP-ID="a",URI="audio.m3u8"',
  '#EXT-X-I-FRAME-STREAM-INF:BANDWIDTH=1,URI="http://cdn.invalid/iframes.m3u8"',
  "#EXT-X-STREAM-INF:BANDWIDTH=2", "video.m3u8", "",
].join("\n");
const playlist = (url: string) => ({ status: 200, data: url.includes("master") ? MASTER : MEDIA, headers: {}, config: { url } });

/** Every token link in a playlist: its path, and the address it stands for. */
const links = (text: string) => [...text.matchAll(/(\/[\w./]+)\?t=([0-9a-f]+)/g)].map((m) => [m[1], resolveStreamToken(m[2])?.resource]);
const hidden = (text: string) => assert.doesNotMatch(text, /invalid/);

function server() {
  const s = Hapi.server();
  s.route(liveRoutes);
  s.route(proxy);
  return s;
}

const EXPECTED = [["/api/proxy/stream", "http://keys.invalid/k?id=1"], ["/api/proxy/stream", `${BASE}init.mp4`]];

test("a portal's live playlists", async () => {
  Object.assign(initialConfig, { providerType: "stalker" });
  const get = axios.get, link = stalkerApi.getChannelLink;
  (axios as any).get = async (url: string) => playlist(url);
  (stalkerApi as any).getChannelLink = async () => ({ js: { cmd: `${BASE}master.m3u8` } });
  try {
    const s = server();
    const t = mintStreamToken("ffrt channel-1", "viewer");
    const master = (await s.inject(`/live.m3u8?t=${t}&proxy=1`)).payload;
    hidden(master);
    assert.deepEqual(links(master), [["/api/proxy", `${BASE}audio.m3u8`], ["/api/proxy", "http://cdn.invalid/iframes.m3u8"], ["/live.m3u8", "ffrt channel-1"]]);
    const media = (await s.inject(`/live.m3u8?t=${t}&play=1&proxy=1`)).payload;
    hidden(media);
    assert.deepEqual(links(media), EXPECTED);
    assert.match(media, /METHOD=AES-128,URI="\/api\/proxy\/stream\?t=[0-9a-f]+",IV=0x01/);
    assert.ok(media.includes('URI="data:text/plain;base64,AAAA"'), "a key inside the playlist stays");
    assert.match(media, /\n\/player\/[0-9a-f]+\.ts\n/);
    assert.equal((await s.inject(`/live.m3u8?t=${t}&play=1&proxy=1`)).payload, media, "the same links on the next refresh");
  } finally { (axios as any).get = get; (stalkerApi as any).getChannelLink = link; }
});

test("an Xtream or M3U channel's live playlists", async () => {
  Object.assign(initialConfig, { providerType: "xtream" });
  const get = httpClient.get, provider = serverManager.getProvider;
  (httpClient as any).get = async (url: string) => playlist(url);
  (serverManager as any).getProvider = () => ({ getChannelLink: async () => ({ js: { cmd: `${BASE}master.m3u8` } }) });
  try {
    const master = String(await liveStreamService.getPlaylist("chan-links", undefined, undefined, "viewer"));
    hidden(master);
    assert.deepEqual(links(master)[1], ["/api/proxy", "http://cdn.invalid/iframes.m3u8"]);
    const media = String(await liveStreamService.getPlaylist("chan-links", "1", undefined, "viewer"));
    hidden(media);
    assert.deepEqual(links(media), EXPECTED);
    assert.equal(await liveStreamService.getPlaylist("chan-links", "1", undefined, "viewer"), media);
  } finally { (httpClient as any).get = get; (serverManager as any).getProvider = provider; }
});

test("no variant's name can make a link the request check refuses", async () => {
  Object.assign(initialConfig, { providerType: "xtream" });
  const get = httpClient.get, provider = serverManager.getProvider;
  const names = ["a/../../up/video.m3u8", "plain.m3u8", `long.m3u8?k=${"a".repeat(5000)}`];
  (httpClient as any).get = async (url: string) => ({ ...playlist(url), data: `#EXTM3U\n${names.map((n) => `#EXT-X-STREAM-INF:BANDWIDTH=1\n${n}`).join("\n")}\n` });
  (serverManager as any).getProvider = () => ({ getChannelLink: async () => ({ js: { cmd: `${BASE}master.m3u8` } }) });
  try {
    const master = String(await liveStreamService.getPlaylist("chan-names", undefined, undefined, "viewer"));
    const lines = master.split("\n").filter((l) => l && !l.startsWith("#"));
    for (const l of lines) assert.equal(suspiciousRequestReason(l, undefined), null, l.slice(0, 80));
    assert.deepEqual(links(master).map(([path]) => path), ["/live.m3u8", "/live.m3u8", "/live.m3u8"]);
    assert.equal(new Set(lines).size, 3);
  } finally { (httpClient as any).get = get; (serverManager as any).getProvider = provider; }
});

test("the relay: keys as they are and never kept, other parts as before", async () => {
  Object.assign(initialConfig, { providerType: "xtream" });
  const key = randomBytes(16);
  const asked: { url: string; headers: any }[] = [];
  const get = httpClient.get, head = httpClient.head;
  (httpClient as any).head = async () => ({ headers: {} });
  (httpClient as any).get = async (url: string, config: any) => {
    asked.push({ url, headers: config.headers });
    if (config.responseType !== "stream") return playlist(url);
    return { status: config.headers.Range ? 206 : 200, data: Readable.from([key], { objectMode: false }), headers: { "content-type": "text/html", "content-length": "16", etag: '"1"' } };
  };
  try {
    const s = server();
    const t = mintStreamToken(`${BASE}media.m3u8`, "viewer-vod");
    const text = (await s.inject(`/api/proxy?t=${t}`)).payload;
    hidden(text);
    assert.deepEqual(links(text), [...EXPECTED, ["/api/proxy/stream", `${BASE}seg7.ts`]]);
    const urls = [...text.matchAll(/\/api\/proxy\/stream\?t=[0-9a-f]+/g)].map((m) => m[0]);

    const keyAnswer = await s.inject(urls[0]);
    assert.deepEqual(keyAnswer.rawPayload, key);
    assert.equal(keyAnswer.headers["content-type"], "application/octet-stream");
    assert.match(String(keyAnswer.headers["cache-control"]), /no-store/);
    assert.equal(keyAnswer.headers.etag, undefined);
    assert.equal(asked.at(-1)!.headers["Accept-Encoding"], "identity");
    assert.equal(streamTracker.list().filter((x) => x.user === "viewer-vod").length, 0, "a key is not a stream");

    const part = await s.inject({ url: urls[2], headers: { range: "bytes=0-15" } });
    assert.equal(part.statusCode, 206);
    assert.match(String(part.headers["content-type"]), /^text\/html/);
    assert.equal(asked.at(-1)!.headers.Range, "bytes=0-15");
    assert.equal(streamTracker.list().filter((x) => x.user === "viewer-vod").length, 1);
  } finally { (httpClient as any).get = get; (httpClient as any).head = head; }
});
