// Writes rust/tests/cases/live.json: live channels of an Xtream or M3U provider (GET and HEAD
// /live.m3u8 and /player/{token}.ts) as Node answers them through hapi, for rust/crates/media/src/live.rs.
//
// A scenario is a channel and what one viewer asks in turn, since each answer depends on the ones before:
// which playlists the master listed, where their segments are, which links were given. Links are random,
// so they are numbered by their first appearance in the scenario and written LINK<n>, in answers and in
// what is asked next: the same number again is the same link again. `tokens` are links made
// beforehand (`c`: the channel's own).
//
// The provider, the network and the app are those of gen-stream-relay.ts (its header says how pages
// are written). Also recorded per step: what was asked of the provider, what was counted ("Now
// watching", played or failed, RequestMetrics), security events and the log. `left`: left to Node.
// `identity`: Node compresses these bytes, Rust does not (recorded without gzip).
// Segments: Node offers codings to the provider, Rust asks for `identity`.
// Run: node scripts/in-temp.mjs rust/tests/cases/gen-live.ts
import crypto from "crypto";
import dns from "dns";
import fs from "fs";
import http from "http";
import net from "net";
import os from "os";
import path from "path";
import zlib from "zlib";

process.env.SQLITE_DB_PATH = fs.mkdtempSync(path.join(os.tmpdir(), "pc-gen-live-"));
process.env.JWT_SECRET = crypto.randomBytes(24).toString("hex");
process.env.LOG_LEVEL = "fatal";
for (const name of ["HOME_NETWORK_STREAMS", "API_RETRIES", "API_TIMEOUT", "PORTALCAST_FRONT_TOKEN", "TRUSTED_PROXIES", "ALLOW_DIRECT_STREAMS"]) delete process.env[name];
const here = path.dirname(new URL(import.meta.url).pathname.replace(/^\/([A-Za-z]:)/, "$1"));

const NAMES: Record<string, string[]> = {
  "tv.invalid": ["203.0.113.5"],
  "portal.invalid": ["192.168.1.5"],
  "cdn.invalid": ["203.0.113.10"],
  "cdn2.invalid": ["203.0.113.12"],
  "lan.invalid": ["192.168.1.9"],
  "lan2.invalid": ["192.168.1.10"],
  "self.invalid": ["127.0.0.1"],
  "dead.invalid": ["203.0.113.99"],
};
const DEAD = ["203.0.113.99"];
(dns as any).lookup = (name: string, options: any, callback: any) => {
  if (typeof options === "function") { callback = options; options = {}; }
  const list = net.isIP(name) ? [name] : NAMES[name];
  if (!list) return callback(Object.assign(new Error(`getaddrinfo ENOTFOUND ${name}`), { code: "ENOTFOUND" }));
  const all = list.map((address) => ({ address, family: net.isIP(address) }));
  if (options?.all) callback(null, all);
  else callback(null, all[0].address, all[0].family);
};

type Frame = "length" | "chunked" | "close" | "cut" | "cut chunk" | "none";
interface Page {
  status?: number; headers?: [string, string][]; text?: string; n?: number; b64?: string; frame?: Frame;
  when?: Record<string, Page>; head?: Page;
}
const bodyOf = (p: Page) => p.text !== undefined ? Buffer.from(p.text) : p.b64 !== undefined ? Buffer.from(p.b64, "base64") : Buffer.from(Array.from({ length: p.n ?? 0 }, (_, i) => i % 251));

interface Step {
  name: string; url: string; method?: string; headers?: Record<string, string>;
  /** Changes to the pages from here on. */
  pages?: Record<string, Page | null>;
  left?: boolean; identity?: boolean;
}
interface Made { resource?: string; variant?: string; how?: "foreign" | "ended"; plain?: boolean }
interface Scenario { name: string; provider: Record<string, unknown>; cmd: string; tokens?: Record<string, Made>; pages: Record<string, Page>; steps: Step[] }

const H = (...headers: [string, string][]) => headers;
const HLS: [string, string] = ["Content-Type", "application/vnd.apple.mpegurl"];
const TS: [string, string] = ["Content-Type", "video/mp2t"];
const GZ = { "accept-encoding": "gzip, deflate" };
const list = (text: string, more: Page = {}): Page => ({ headers: H(HLS), text, ...more });
const away = (location: string, status = 302): Page => ({ status, headers: [["Location", location]] });
const media = (first: number, count: number, name = "seg") => list(`#EXTM3U\n#EXT-X-MEDIA-SEQUENCE:${first}\n${Array.from({ length: count }, (_, i) => `#EXTINF:4,\n${name}${first + i}.ts\n`).join("")}`);
const segs = (dir: string, first: number, count: number, name = "seg") => Object.fromEntries(Array.from({ length: count }, (_, i) => [`${dir}${name}${first + i}.ts`, { headers: H(TS), n: 1000 + first + i } as Page]));

const xtream = { providerType: "xtream", hostname: "tv.invalid", port: 80, https: false, m3uUrl: "", xmltvUrl: "" };
const m3u = { ...xtream, providerType: "m3u", m3uUrl: "http://tv.invalid/list.m3u" };
const D = "tv.invalid/live/u/p/";
const C = `http://${D}7.m3u8`;
const c = `${D}7.m3u8`;
const live = (more = "") => `/live.m3u8?t={c}&id=7&proxy=1${more}`;
const S = (name: string, url: string, more: Partial<Step> = {}): Step => ({ name, url, ...more });

const MASTER = (t: string) => `#EXTM3U
#EXT-X-MEDIA:TYPE=AUDIO,GROUP-ID="a",NAME="English",URI="audio/en.m3u8?t=${t}"
#EXT-X-SESSION-KEY:METHOD=AES-128,URI="key.bin"
#EXT-X-STREAM-INF:BANDWIDTH=1000,AUDIO="a"
hd/index.m3u8?t=${t}
#EXT-X-STREAM-INF:BANDWIDTH=500,AUDIO="a"\r
sd/index.m3u8?t=${t}\r
#EXT-X-STREAM-INF:BANDWIDTH=100
http://cdn.invalid/low.m3u8
`;
const KEYS = `#EXTM3U
#EXT-X-MEDIA-SEQUENCE:20
#EXT-X-KEY:METHOD=AES-128,URI="http://cdn.invalid/k?id=1",IV=0x1
#EXT-X-MAP:URI="init.mp4"
#EXT-X-KEY:METHOD=SAMPLE-AES,URI="skd://x"

#EXTINF:4,\r
/abs/a.ts?x=1\r
#EXTINF:4,
  http://cdn.invalid/b.ts
nested/more.m3u8
 # not a tag
#EXT-X-PART:DURATION=1,URI="p1.mp4"
`;
const segment = (page: Page, more: Partial<Step> = {}) => S("the segment", "/player/LINK0.ts", { pages: { [`${D}seg5.ts`]: page }, ...more });
/** A channel whose own address lists the segments, and what one of them answers. */
const one = (name: string, page: Page, more: Partial<Step> = {}): Scenario => ({
  name: `a segment: ${name}`, provider: xtream, cmd: C, pages: { [c]: media(5, 1) }, steps: [S("the channel", live()), segment(page, more), S("again", "/player/LINK0.ts", more.left || more.identity ? { left: more.left, identity: more.identity, headers: more.headers } : {})],
});
const first = (name: string, page: Page, more: Partial<Step> = {}): Scenario => ({
  name: `the channel: ${name}`, provider: xtream, cmd: C, pages: { [c]: page }, steps: [S("asked", live(), more), S("asked again", live(), more)],
});

const scenarios: Scenario[] = [
  {
    name: "a master with qualities and an audio track", provider: xtream, cmd: C,
    pages: { [c]: list(MASTER("1")), [`${D}hd/index.m3u8?t=1`]: media(7, 3), [`${D}audio/en.m3u8?t=1`]: media(7, 3, "a"), "cdn.invalid/low.m3u8": media(1, 2), ...segs(`${D}hd/`, 7, 5), ...segs(`${D}audio/`, 7, 5, "a"), ...segs("cdn.invalid/", 1, 2) },
    steps: [
      S("the channel", live()), S("again: the same links", live()),
      S("the first quality", "/live.m3u8?t=LINK2&play=1"), S("the audio", "/live.m3u8?t=LINK0&play=1"), S("another host", "/live.m3u8?t=LINK4&play=1", { headers: { origin: "https://app.example.org" } }),
      S("a segment", "/player/LINK5.ts", { headers: { "user-agent": "Player/1", accept: "video/*", referer: "https://play.example.org/", cookie: "a=b" } }), S("the same, shared", "/player/LINK5.ts"), S("without .ts", "/player/LINK6"),
      S("the audio's, under the same number", "/player/LINK8.ts"), S("from another host", "/player/LINK11.ts"),
      S("a refresh", "/live.m3u8?t=LINK2&play=1", { pages: { [`${D}hd/index.m3u8?t=1`]: media(8, 3) } }), S("its new segment", "/player/LINK13.ts"), S("one no longer listed", "/player/LINK5.ts", { headers: { range: "bytes=0-9" } }),
      S("the channel with play", live("&play=1")), S("HEAD", live(), { method: "HEAD" }), S("a TV", live(), { headers: { "user-agent": "Mozilla/5.0 (SMART-TV; Tizen 5.0)" } }), S("proxy=0", "/live.m3u8?t={c}&proxy=0"),
      S("an old link's subpath", "/live.m3u8?t={c}&play=1&subpath=sd%2Findex.m3u8%3Ft%3D0", { pages: { [`${D}sd/index.m3u8?t=1`]: media(3, 1) } }), S("a subpath elsewhere", "/live.m3u8?t={c}&play=1&subpath=http%3A%2F%2F127.0.0.1%3A3000%2Fapi"), S("play twice", live("&play=1&play=1"), { left: true }),
    ],
  },
  {
    name: "a playlist whose token ran out", provider: xtream, cmd: C,
    pages: { [c]: list(MASTER("1")), [`${D}hd/index.m3u8?t=1`]: media(7, 2), ...segs(`${D}hd/`, 7, 5) },
    steps: [
      S("the channel", live()), S("a quality", "/live.m3u8?t=LINK2&play=1"),
      S("refused: the master again", "/live.m3u8?t=LINK2&play=1", { pages: { [`${D}hd/index.m3u8?t=1`]: { status: 403, text: "expired" }, [c]: list(MASTER("2")), [`${D}hd/index.m3u8?t=2`]: media(8, 2) } }),
      S("known by its new name", "/live.m3u8?t=LINK2&play=1"), S("a segment", "/player/LINK6.ts"),
      S("empty, then empty", "/live.m3u8?t=LINK2&play=1", { pages: { [`${D}hd/index.m3u8?t=2`]: list("") } }),
      S("the second try fails too", "/live.m3u8?t=LINK2&play=1", { pages: { [`${D}hd/index.m3u8?t=2`]: { status: 404, headers: H(["Content-Type", "text/html"]), text: "<h1>gone</h1>" } } }),
      S("the master fails", "/live.m3u8?t=LINK2&play=1", { pages: { [c]: { status: 502, text: "bad" } } }),
      S("the channel while it fails", live()),
    ],
  },
  {
    name: "keys, parts and nested playlists", provider: xtream, cmd: C, pages: { [c]: list("#EXTM3U\n#EXT-X-STREAM-INF:BANDWIDTH=1\nv/x.m3u8\n"), [`${D}v/x.m3u8`]: list(KEYS), "tv.invalid/abs/a.ts?x=1": { headers: H(TS), n: 500 }, "cdn.invalid/b.ts": { headers: H(TS), n: 600 } },
    steps: [S("the channel", live()), S("the quality", "/live.m3u8?t=LINK0&play=1"), S("again", "/live.m3u8?t=LINK0&play=1"), S("a segment", "/player/LINK3.ts"), S("on another host", "/player/LINK4.ts")],
  },
  {
    name: "a channel that is its own playlist, moved", provider: m3u, cmd: "http://tv.invalid/ch/9", pages: { "tv.invalid/ch/9": away("http://cdn.invalid/x/y/live.m3u8?s=1"), "cdn.invalid/x/y/live.m3u8?s=1": media(100, 3), ...segs("cdn.invalid/x/y/", 100, 5) },
    steps: [
      S("the channel", live()), S("a segment", "/player/LINK0.ts"), S("gzip accepted, playlist", live(), { headers: GZ }), S("a part of a segment, not honoured", "/player/LINK1.ts", { headers: { range: "bytes=10-19" } }), S("HEAD of a segment", "/player/LINK1.ts", { method: "HEAD" }),
      S("a part, honoured", "/player/LINK2.ts", { headers: { range: "bytes=0-4", "user-agent": "P" }, pages: { "cdn.invalid/x/y/seg102.ts": { when: { "bytes=0-4": { status: 206, headers: H(TS, ["Content-Range", "bytes 0-4/1102"], ["Server", "nginx"], ["ETag", '"s"']), n: 5 } } } } }),
      S("a refresh", live(), { pages: { "cdn.invalid/x/y/live.m3u8?s=1": media(101, 3) } }), S("the channel refuses once more", live(), { pages: { "tv.invalid/ch/9": { status: 403, text: "no" } } }),
    ],
  },
  {
    name: "links from before", provider: xtream, cmd: C,
    tokens: { v: { variant: "hd/index.m3u8?t=0" }, s: { resource: `${C}<_>8<_>hd/index.m3u8`, plain: true }, o: { resource: `${C}<_>7`, plain: true }, x: { resource: `${C}<_>99<_>hd/index.m3u8`, plain: true }, n: { resource: `${C}<_>8<_>elsewhere/none.m3u8`, plain: true }, b: { resource: C, plain: true } },
    pages: { [c]: list("#EXTM3U\nhd/index.m3u8\nsd/index.m3u8?t=1\n"), [`${D}hd/index.m3u8`]: media(7, 2), ...segs(`${D}hd/`, 7, 2) },
    steps: [S("a segment, its playlist not read yet", "/player/{s}.ts"), S("a segment without a list", "/player/{o}.ts"), S("a quality by its old name", "/live.m3u8?t={v}&play=1"), S("one that is not there", "/player/{x}.ts"), S("in a playlist that is not there", "/player/{n}.ts"), S("a link to no segment", "/player/{b}.ts", { left: true })],
  },
  {
    name: "a segment while the channel is away", provider: xtream, cmd: C, tokens: { s: { resource: `${C}<_>8`, plain: true } }, pages: { [c]: { status: 404, text: "gone" } }, steps: [S("not found", "/player/{s}.ts"), S("too many requests", "/player/{s}.ts", { pages: { [c]: { status: 429 } } })],
  },
  {
    name: "tokens", provider: xtream, cmd: C, tokens: { f: { how: "foreign" }, e: { how: "ended" } }, pages: { [c]: media(1, 1) },
    steps: [S("foreign", "/live.m3u8?t={f}"), S("ended", "/live.m3u8?t={e}"), S("foreign, a segment", "/player/{f}.ts", { headers: { origin: "https://app.example.org" } }), S("ended, a segment", "/player/{e}.ts"), S("foreign, HEAD", "/player/{f}.ts", { method: "HEAD" }), S("unknown", `/live.m3u8?t=${"f".repeat(32)}`, { left: true }), S("none", "/live.m3u8", { left: true }), S("no token's form", "/player/abc.ts", { left: true })],
  },
  first("404", { status: 404, text: "gone" }), first("403", { status: 403, text: "no" }), first("500", { status: 500, text: "x" }), first("429", { status: 429, text: "slow" }),
  first("nothing in it", list("")), first("a page", { headers: H(["Content-Type", "text/html"]), text: "<html>\nno\n</html>" }), first("a JSON object", { headers: H(["Content-Type", "application/json"]), text: '{"error":"max connections"}' }), first("a JSON number", { text: "7" }, { left: true }),
  first("cut", list("#EXTM3U\nx.ts\n", { frame: "cut" })), first("a line that is no address", list("#EXTM3U\nhttp://\n")), first("a 302 without a place", { status: 302, text: "" }), first("in chunks, with a mark", list("﻿#EXTM3U\n#EXT-X-MEDIA-SEQUENCE:3\nx.ts", { frame: "chunked" })),
  first("packed", { headers: H(HLS, ["Content-Encoding", "gzip"]), b64: zlib.gzipSync("#EXTM3U\nx.ts\n").toString("base64") }), first("packed with br", { headers: H(HLS, ["Content-Encoding", "br"]), b64: zlib.brotliCompressSync("#EXTM3U\nx.ts\n").toString("base64") }, { left: true }),
  { name: "the channel: nobody there", provider: xtream, cmd: "http://dead.invalid/7.m3u8", pages: {}, steps: [S("asked", live())] },
  { name: "the channel: this machine", provider: xtream, cmd: "http://127.0.0.1:3000/7.m3u8", pages: {}, steps: [S("asked", live())] },
  { name: "the channel: not http", provider: m3u, cmd: "rtmp://cdn.invalid/7", pages: {}, steps: [S("asked", live(), { left: true })] },
  one("404", { status: 404, headers: H(["Content-Type", "text/html"]), text: "gone" }), one("no type", { n: 50 }), one("nothing in it", { headers: H(TS), n: 0 }), one("429", { status: 429, text: "slow" }), one("cut", { headers: H(TS), n: 900, frame: "cut" }), one("in chunks", { headers: H(TS), n: 40000, frame: "chunked" }),
  one("a part of one that is gone", { status: 404, headers: H(["Content-Type", "text/html"]), text: "gone" }, { headers: { range: "bytes=0-9" } }),
  first("numbered by microseconds", media(1_797_000_000_000_000, 2)), first("numbered past what JavaScript counts", media(9_007_199_254_740_992, 1), { left: true }),
  one("moved", away("http://cdn.invalid/s.ts")), one("octet-stream, gzip accepted", { headers: H(["Content-Type", "application/octet-stream"]), n: 3000 }, { headers: GZ, identity: true }),
  { name: "a segment: nobody there", provider: xtream, cmd: C, pages: { [c]: list("#EXTM3U\nhttp://dead.invalid/1.ts\n") }, steps: [S("the channel", live()), S("the segment", "/player/LINK0.ts")] },
];

const sha1 = (b: Buffer) => crypto.createHash("sha1").update(b).digest("hex");

async function main() {
  // The waits before a retry, cut to nothing.
  const waits: number[] = [];
  const later = globalThis.setTimeout;
  (globalThis as any).setTimeout = (fn: any, ms?: number, ...args: any[]) => {
    if (ms && ms >= 1000 && /httpClient\.ts/.test(new Error().stack ?? "")) { waits.push(ms); return later(fn, 0, ...args); }
    return later(fn, ms, ...args);
  };

  let pages: Record<string, Page> = {};
  let asked: { asked: string; headers: Record<string, string> }[] = [];
  let rawNames: string[] = [];
  const open = new Set<net.Socket>();
  const stub = net.createServer((socket) => {
    open.add(socket);
    socket.on("close", () => open.delete(socket));
    socket.on("error", () => undefined);
    let got = "";
    socket.on("data", (data) => {
      got += data.toString("latin1");
      if (!got.endsWith("\r\n\r\n")) return;
      const [first, ...lines] = got.trimEnd().split("\r\n");
      got = "";
      const [method, target] = first.split(" ");
      const headers: Record<string, string> = {};
      for (const line of lines) { const at = line.indexOf(": "); headers[line.slice(0, at).toLowerCase()] = line.slice(at + 2); }
      if (method === "GET" && !rawNames.length) rawNames = lines.map((l) => l.split(":")[0]);
      const key = `${headers.host}${target}`;
      asked.push({ asked: `${method} ${key}`, headers });
      let page = pages[key] ?? { status: 404, headers: [["Content-Type", "text/plain"]], text: "no such page" };
      page = (headers.range && page.when?.[headers.range]) || page;
      if (method === "HEAD" && page.head) page = { ...page.head, frame: page.head.frame ?? "length" };
      const frame = page.frame ?? "length";
      if (frame === "none") return void socket.destroy();
      const body = bodyOf(page);
      let head = `HTTP/1.1 ${page.status ?? 200} Recorded\r\n${(page.headers ?? []).map(([k, v]) => `${k}: ${v}\r\n`).join("")}`;
      if (frame === "length" || frame === "cut") head += `Content-Length: ${body.length + (frame === "cut" ? 100 : 0)}\r\n`;
      if (frame === "chunked" || frame === "cut chunk") head += "Transfer-Encoding: chunked\r\n";
      if (frame === "close") head += "Connection: close\r\n";
      socket.write(head + "\r\n");
      const bye = () => setTimeout(() => socket.destroy(), 30);
      if (method === "HEAD") return void (frame === "close" && socket.end());
      if (frame === "length") return void socket.write(body);
      if (frame === "close") return void socket.end(body);
      if (frame === "cut") return void socket.write(body, bye);
      for (let i = 0; i < body.length; i += 16384) {
        const chunk = body.subarray(i, i + 16384);
        socket.write(`${chunk.length.toString(16)}\r\n`); socket.write(chunk); socket.write("\r\n");
      }
      if (frame === "chunked") socket.write("0\r\n\r\n"); else bye();
    });
  });
  await new Promise<void>((done) => stub.listen(0, "127.0.0.1", done));
  const port = (stub.address() as net.AddressInfo).port;
  const closed = net.createServer();
  await new Promise<void>((done) => closed.listen(0, "127.0.0.1", done));
  const closedPort = (closed.address() as net.AddressInfo).port;
  await new Promise<void>((done) => closed.close(() => done()));

  let appPort = 0; // connections to hapi are real ones
  const connect = net.connect;
  const detour = (options: any, callback: any) => {
    if (typeof options !== "object" || options.port === appPort) return (connect as any)(options, callback);
    const host = options.host ?? options.hostname;
    const dead = (NAMES[host] ?? []).some((a) => DEAD.includes(a));
    // The relay's own check of the address runs first, as it does for a real connection.
    const lookup = (_h: string, o: any, cb: any) => (options.lookup ?? dns.lookup)(host, { all: true }, (err: any) => {
      if (err) cb(err);
      else if (o?.all) cb(null, [{ address: "127.0.0.1", family: 4 }]);
      else cb(null, "127.0.0.1", 4);
    });
    if (net.isIP(host)) return (connect as any)({ host: "127.0.0.1", port }, callback);
    return (connect as any)({ host: "stub.invalid", port: dead ? closedPort : port, lookup }, callback);
  };
  (net as any).connect = detour;
  (net as any).createConnection = detour;

  // Every cache of node-cache's kind, so that the shared segments can be emptied between channels.
  const NodeCache = (await import("node-cache")).default as any;
  const caches = new Set<any>();
  const set = NodeCache.prototype.set;
  NodeCache.prototype.set = function (...args: any[]) { caches.add(this); return set.apply(this, args); };
  const clearSegments = () => { for (const cache of caches) cache.flushAll(); };
  const { initDB } = await import("../../../src/db");
  await initDB();
  const Hapi = await import("@hapi/hapi");
  const { serverConfig, initialConfig } = await import("../../../src/config/server");
  const { registerSecurityHeaders } = await import("../../../src/infra/webApp");
  const { registerHttpCaching } = await import("../../../src/infra/httpCaching");
  const { upstreamFacts } = await import("../../../src/infra/upstreamGuard");
  const { clientIp } = await import("../../../src/infra/clientIp");
  const { liveRoutes } = await import("../../../src/routes/streaming/live");
  const { liveStreamService } = await import("../../../src/services/LiveStreamService");
  const { serverManager } = await import("../../../src/serverManager");
  const { XtreamClient } = await import("../../../src/providers/xtream-client");
  const { requestMetrics } = await import("../../../src/services/RequestMetrics");
  const tokens = await import("../../../src/services/StreamTokens");
  const { streamTracker } = await import("../../../src/services/StreamTracker");
  const { StreamFailure } = await import("../../../src/models/StreamFailure");
  const { SecurityEvent } = await import("../../../src/models/SecurityEvent");
  const { setLogBroadcaster } = await import("../../../src/infra/logger");
  // Both kinds of provider give a channel's command back as its address.
  (serverManager as any).getProvider = () => ({ getChannelLink: XtreamClient.prototype.getChannelLink });
  let metrics: { ok: boolean; status: number | null }[] = [];
  (requestMetrics as any).record = (_kind: string, outcome: string, status?: number) => { metrics.push({ ok: outcome === "success", status: status ?? null }); };

  const server = Hapi.server({ routes: serverConfig.routes, host: "127.0.0.1", port: 0 });
  server.route(liveRoutes);
  registerHttpCaching(server);
  registerSecurityHeaders(server);
  let log: string[] = [];
  setLogBroadcaster((_level, message) => { if (/^(Error generating|\[Player\])/.test(message)) log.push(message); });
  // The access line of src/server.ts.
  server.events.on("response", (request) => {
    const r = request.response as any;
    log.push(`${clientIp(request)}: ${request.method.toUpperCase()} ${request.path} --> ${typeof r?.statusCode === "number" ? r.statusCode : r?.output?.statusCode}${request.info.responded ? " (N ms)" : ""}${r?.isBoom && r.output?.statusCode >= 500 ? ` [${r.message}]` : ""}`);
  });
  await server.start();
  appPort = server.info.port as number;
  const sleep = (ms: number) => new Promise((r) => later(r, ms));

  interface Answer { status: number; headers: Record<string, string>; stamp: string[]; body: Buffer; whole: boolean }
  const ask = (method: string, url: string, headers: Record<string, string>, leaves?: number) => new Promise<Answer>((resolve, reject) => {
    const req = http.request({ host: "127.0.0.1", port: appPort, method, path: url, headers, agent: false }, (res) => {
      const chunks: Buffer[] = [];
      let size = 0;
      const done = () => {
        const out: Record<string, string> = {}, stamp: string[] = [];
        for (const [k, v] of Object.entries(res.headers)) {
          if (["connection", "keep-alive", "transfer-encoding"].includes(k)) continue;
          if (["x-iptv", "x-catalog-version", "x-home-version"].includes(k)) stamp.push(k); else out[k] = String(v);
        }
        resolve({ status: res.statusCode!, headers: out, stamp, body: Buffer.concat(chunks), whole: res.complete });
      };
      res.on("data", (c) => {
        chunks.push(c); size += c.length;
        if (leaves && size >= leaves) { res.destroy(); }
      });
      res.on("error", () => undefined);
      res.on("close", done);
    });
    req.on("error", reject);
    req.end();
  });

  const out: string[] = [];
  let total = 0, left = 0;
  for (const [i, sc] of scenarios.entries()) {
    Object.assign(initialConfig, sc.provider);
    (liveStreamService as any).cache.flushAll();
    const itemId = String(i + 1);
    const about = { kind: "live", label: `Channel ${itemId}`, category: "News", itemType: "live", itemId, profileId: 3, resolve: { cmd: sc.cmd } } as any;
    const made: Record<string, Made> = { c: {}, ...sc.tokens };
    const ids: Record<string, string> = {};
    // A user of its own: links are reused per user, and segments shared per channel.
    const user = `viewer${itemId}@example.org`;
    for (const [name, m] of Object.entries(made)) {
      ids[name] = tokens.mintStreamToken(m.resource ?? sc.cmd, user, undefined, m.plain ? undefined : { ...about, ...(m.variant ? { variant: m.variant } : {}) });
      const held = tokens.heldToken(ids[name])!;
      if (m.how === "foreign") held.firstIp = "203.0.113.77";
      if (m.how === "ended") held.lastSeen = 0;
    }
    pages = { ...sc.pages };
    const named: string[] = [];
    const steps: string[] = [];
    for (const s of sc.steps) {
      for (const [k, page] of Object.entries(s.pages ?? {})) if (page) pages[k] = page; else delete pages[k];
      const url = s.url.replace(/\{(\w)\}/g, (_, n) => ids[n]).replace(/LINK(\d+)/g, (_, n) => { if (!named[n]) throw new Error(`${sc.name}: ${s.name}: no link ${n}`); return named[n]; });
      const run = async (headers: Record<string, string>) => {
        await StreamFailure.destroy({ where: {} });
        await StreamFailure.create({ profileId: 3, itemType: "live", itemId, failureCount: 1, attemptTokens: ["earlier"] } as any);
        asked = []; log = []; waits.length = 0; metrics = [];
        (streamTracker as any).sessions.clear();
        const events = Number(await SecurityEvent.count());
        const answer = await ask(s.method ?? "GET", url, headers);
        await sleep(/cut/.test(sc.name) ? 60 : 15);
        const isShady = /^foreign|^unknown/.test(s.name) && url.startsWith("/live") || /^foreign/.test(s.name);
        if (isShady) for (let n = 0; n < 60 && Number(await SecurityEvent.count()) === events; n++) await sleep(100);
        const fresh = (await SecurityEvent.findAll({ offset: events, limit: 10, order: [["id", "ASC"]], raw: true })) as any[];
        const row: any = await StreamFailure.findOne({ where: { itemType: "live", itemId }, raw: true });
        const links: unknown[] = [];
        const isText = /mpegurl|json|html/.test(answer.headers["content-type"] ?? "") && !answer.headers["content-range"];
        const enc = answer.headers["content-encoding"];
        const body = enc === "gzip" ? zlib.gunzipSync(answer.body) : answer.body;
        const text = isText ? body.toString("utf8").replace(/(\?t=|\/player\/)([0-9a-f]{32})/g, (_, before: string, link: string) => {
          let at = named.indexOf(link);
          if (at < 0) {
            at = named.push(link) - 1;
            const { createdAt, lastSeen, attemptId, ...entry } = tokens.heldToken(link)!;
            links.push(entry);
          }
          return `${before}LINK${at}`;
        }) : undefined;
        const kept: Record<string, string> = { ...answer.headers };
        delete kept.date;
        return {
          answer: { status: answer.status, headers: kept, stamped: answer.stamp.length > 0, length: body.length, whole: answer.whole, ...(text !== undefined ? { text } : { sha1: sha1(body) }) },
          ...(links.length ? { links } : {}), asked, metrics,
          touches: streamTracker.list().map((t) => ({ type: t.type, ip: t.ip, resource: t.resource, user: t.user, kind: t.kind, label: t.label, category: t.category })),
          counted: row.failureCount === 0 ? { ok: true } : row.failureCount > 1 ? { ok: false, status: row.lastStatus, error: row.lastError, host: row.upstreamHost } : null,
          ...(fresh.length ? { events: fresh.map((e) => ({ kind: e.kind, path: e.path.replace(/[0-9a-f]{32}/, "TOKEN"), detail: e.detail })) } : {}),
          log: log.map((l) => l.replace(/ECONNREFUSED .*?(?=\)|$)/, "ECONNREFUSED").replace(/\/player\/[0-9a-f]{32}/, "/player/TOKEN")),
        };
      };
      const step: any = { name: s.name, url: s.url, method: s.method, headers: s.headers, pages: s.pages };
      if (s.left) {
        const { answer } = await run(s.headers ?? {});
        steps.push(JSON.stringify({ ...step, left: true, answer: { status: answer.status } }));
        left++;
      } else if (s.identity) {
        const first = await run(s.headers ?? {});
        const { "accept-encoding": _, ...plain } = s.headers ?? {};
        const second = await run(plain);
        steps.push(JSON.stringify({ ...step, ...second, asked: first.asked, metrics: first.metrics, counted: first.counted, nodeCompressed: first.answer.headers }));
      } else {
        steps.push(JSON.stringify({ ...step, ...(await run(s.headers ?? {})) }));
      }
      total++;
    }
    out.push(`{"head":${JSON.stringify({ name: sc.name, facts: upstreamFacts(), direct: true, home: true, cmd: sc.cmd, user, meta: about, tokens: made, pages: sc.pages })},"steps":[\n${steps.join(",\n")}]}`);
    // The next scenario's channel may have the same address: its segments are its own.
    clearSegments();
  }
  const file = path.join(here, "live.json");
  fs.writeFileSync(file, `{"names":${JSON.stringify(NAMES)},"dead":${JSON.stringify(DEAD)},\n"scenarios":[\n${out.join(",\n")}]}\n`);
  console.log(`live.json: ${scenarios.length} channels, ${total} requests, ${left} left to Node, ${fs.statSync(file).size} bytes`);
}

main().then(() => process.exit(0), (e) => { console.error(e); process.exit(1); });
