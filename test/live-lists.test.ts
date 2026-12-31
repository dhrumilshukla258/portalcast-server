// A channel with several playlists (qualities, separate audio): each numbers its own segments, so
// each keeps its own (services/LiveStreamService.ts); old ones are dropped.
import test from "node:test";
import assert from "node:assert/strict";
import { initialConfig } from "@/config/server";
import { liveStreamService } from "@/services/LiveStreamService";
import { setActiveSlot } from "@/config/profileSlots";
import { primeSegment, pruneSegments, readSegment } from "@/services/segmentCache";
import { mintOrReuseStreamToken, resolveStreamToken, resolveStreamTokenFor } from "@/services/StreamTokens";
import { serverManager } from "@/serverManager";
import { httpClient } from "@/streaming/httpClient";
import { relayLink } from "@/streaming/playlistLinks";

const BASE = "http://portal.invalid/live/";
const NAMES = ["hd/index.m3u8?t=1", "sd/index.m3u8?t=1", "mix.m3u8?q=1", "mix.m3u8?q=2", "http://cdn.invalid/audio/index.m3u8", "plain.m3u8"];
const MASTER = `#EXTM3U\n#EXT-X-MEDIA:TYPE=AUDIO,GROUP-ID="a",URI="${NAMES[4]}"\n${NAMES.filter((n) => n !== NAMES[4]).map((n) => `#EXT-X-STREAM-INF:BANDWIDTH=1\n${n}`).join("\n")}\n`;
const media = (first: number, count: number) =>
  `#EXTM3U\n#EXT-X-MEDIA-SEQUENCE:${first}\n${Array.from({ length: count }, (_, i) => `#EXTINF:4,\nseg${first + i}.ts`).join("\n")}\n`;

/** Runs with every media playlist answering `list()`, and segments answering their own address. */
async function withChannel(list: (url: string) => string | { status: number; data: string }, fn: (asked: string[]) => Promise<void>) {
  Object.assign(initialConfig, { providerType: "xtream" });
  const get = httpClient.get, provider = serverManager.getProvider;
  const asked: string[] = [];
  (httpClient as any).get = async (url: string, config: any) => {
    asked.push(url);
    if (config?.responseType) return { status: 200, data: Buffer.from(url), headers: { "content-type": "video/mp2t" }, config: { url } };
    const got = url.endsWith("master.m3u8") ? MASTER : list(url);
    return { ...(typeof got === "string" ? { status: 200, data: got } : got), headers: {}, config: { url } };
  };
  // A channel called own-… is its own playlist.
  (serverManager as any).getProvider = () => ({ getChannelLink: async (cmd: string) => ({ js: { cmd: `${BASE}${cmd.startsWith("own-") ? "own" : "master"}.m3u8` } }) });
  try { await fn(asked); } finally { (httpClient as any).get = get; (serverManager as any).getProvider = provider; }
}
const play = async (cmd: string, name: string) => String(await liveStreamService.getPlaylist(cmd, "1", name, "viewer"));
/** The resource ids behind a playlist's segment links. */
const segments = (text: string) => [...text.matchAll(/\/player\/([0-9a-f]+)\.ts/g)].map((m) => resolveStreamToken(m[1])!.resource);
const fetched = async (id: string) => String((await liveStreamService.getSegmentByResourceId(id, {}, "viewer")).data);
/** Where segment `n` of a playlist is. */
const at = (name: string, n: number) => new URL(`seg${n}.ts`, new URL(name, BASE)).href;

test("every playlist keeps its own segments under the same numbers", async () => {
  await withChannel((url) => (url.includes("q=2") ? media(7, 2).replace(/seg/g, "two/seg") : media(7, 2)), async (asked) => {
    await liveStreamService.getPlaylist("lists-1", undefined, undefined, "viewer");
    const texts = [];
    for (const name of NAMES) texts.push(await play("lists-1", name));
    const ids = texts.map(segments);
    assert.equal(new Set(ids.flat()).size, NAMES.length * 2);
    for (const [i, name] of NAMES.entries()) {
      const want = name.includes("q=2") ? `${BASE}two/seg7.ts` : at(name, 7);
      assert.equal(await fetched(ids[i][0]), want, name);
      assert.equal(await play("lists-1", name), texts[i], "the same links on the next refresh");
    }
    assert.equal(asked.filter((u) => u.endsWith("seg7.ts")).length, NAMES.length, "each fetched once");
  });
});

test("a segment asked for before its playlist: that playlist is read", async () => {
  await withChannel(() => media(7, 2), async (asked) => {
    await play("lists-2", NAMES[0]);
    asked.length = 0;
    assert.equal(await fetched(`lists-2<_>8<_>${NAMES[4]}`), at(NAMES[4], 8));
    assert.deepEqual(asked, [NAMES[4], at(NAMES[4], 8)]);
    // A link from before the playlist was part of it: the variant played when none is named.
    assert.equal(await fetched("lists-2<_>8"), at(NAMES[5], 8));
    await assert.rejects(liveStreamService.getSegmentByResourceId("lists-2<_>99<_>sd/index.m3u8", {}, "viewer"), /not found/);
  });
});

test("what is no playlist is an error the app asks again after, and the segments stay known", async () => {
  let page: string | { status: number; data: string } = media(50, 2);
  await withChannel(() => page, async (asked) => {
    await play("lists-error", NAMES[0]);
    const own = () => liveStreamService.getPlaylist("own-error", undefined, undefined, "viewer");
    assert.equal(typeof (await own()), "string");
    for (const [status, data, code] of [[503, "busy", 503], [403, "no", 502], [404, "gone", 502], [200, "<html>\nbusy\n</html>", 502], [200, "", 502]] as const) {
      page = { status, data };
      assert.deepEqual(await liveStreamService.getPlaylist("lists-error", "1", NAMES[0], "viewer"), { error: `Upstream Error ${code}`, code });
      asked.length = 0;
      assert.deepEqual(await own(), { error: `Upstream Error ${code}`, code });
      assert.equal(asked.length, 2);
    }
    // Without another look at the playlist.
    asked.length = 0;
    assert.equal(await fetched("lists-error<_>51<_>hd/index.m3u8"), at(NAMES[0], 51));
    assert.deepEqual(asked, [at(NAMES[0], 51)]);
    asked.length = 0;
    assert.equal(await fetched("own-error<_>51"), `${BASE}seg51.ts`);
    assert.deepEqual(asked, [`${BASE}seg51.ts`]);
  });
});

test("segments far behind the newest are dropped, those still listed are not", async () => {
  let first = 0, count = 5;
  await withChannel(() => media(first, count), async (asked) => {
    const kept = () => (liveStreamService as any).cache.get("lists-3").lists.get("hd/index.m3u8") as Map<number, string>;
    for (first = 0; first < 600; first += 3) await play("lists-3", NAMES[0]);
    assert.ok(kept().size <= 105, String(kept().size));
    assert.equal(kept().get(601), at(NAMES[0], 601));
    // The provider starts again from 1.
    first = 1;
    await play("lists-3", NAMES[0]);
    assert.equal(kept().size, 5);
    // A long playlist stays whole: its start plays without reading it again.
    count = 500;
    const ids = segments(await play("lists-3", NAMES[0]));
    asked.length = 0;
    assert.equal(await fetched(ids[10]), at(NAMES[0], 11));
    assert.deepEqual(asked, [at(NAMES[0], 11)]);
  });
  const some = new Map([[1, "a"], [2, "b"]]);
  pruneSegments(some, 9, 8);
  assert.equal(some.size, 2, "a playlist without segments drops nothing");
  // Started again a little lower: nothing above the newest stays.
  const again = new Map([[40, "a"], [41, "b"], [50, "c"]]);
  pruneSegments(again, 40, 41, 0);
  assert.deepEqual([...again.keys()], [40, 41]);
});

test("two profiles whose portals use the same commands share no segment", async () => {
  const give = (text: string) => async () => ({ data: Buffer.from(text), contentType: "video/mp2t" });
  try {
    primeSegment("same<_>1", give("first"));
    setActiveSlot(1);
    assert.equal(await readSegment("same<_>1"), undefined);
    primeSegment("same<_>1", give("second"));
    assert.equal(String((await readSegment("same<_>1"))?.data), "second");
  } finally {
    setActiveSlot(0);
  }
  assert.equal(String((await readSegment("same<_>1"))?.data), "first");
});

test("a live playlist's parts end after half an hour, other links after six; neither counts as invalid", () => {
  const now = Date.now;
  const tokenOf = (link: string) => link.split("t=")[1];
  const live = tokenOf(relayLink("http://keys.invalid/a", "key", { userLabel: "viewer", live: true }));
  const film = tokenOf(relayLink("http://keys.invalid/b", "key", { userLabel: "viewer" }));
  const channel = mintOrReuseStreamToken("channel", "viewer");
  try {
    Date.now = () => now() + 25 * 60_000;
    assert.ok(resolveStreamToken(live));
    Date.now = () => now() + 56 * 60_000;
    assert.equal(resolveStreamToken(live), null);
    assert.ok(resolveStreamToken(film) && resolveStreamToken(channel));
    const request = { app: {} as any, info: { remoteAddress: "198.51.100.1" }, headers: {}, query: {} };
    assert.equal(resolveStreamTokenFor(request, live), null);
    assert.equal(request.app.streamTokenKnown, true);
    const other = { ...request, app: {} as any };
    assert.equal(resolveStreamTokenFor(other, "0".repeat(32)), null);
    assert.equal(other.app.streamTokenKnown, undefined);
  } finally { Date.now = now; }
});
