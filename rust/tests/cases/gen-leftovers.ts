// Writes rust/tests/cases/leftovers.json: what Node's own code answers where Rust has still left a request to
// Node, for rust/crates/play/src/downloads.rs and rust/crates/media/src/local_hls.rs.
//
//  - `downloads`: GET and HEAD /api/v2/download (src/routes/stalkerV2/downloads.ts) for an Xtream provider, through
//    hapi on a real connection, with every provider a stand-in on this machine (as gen-stream-relay.ts: names
//    come from NAMES, every connection ends at one small stub which answers from the case's `pages` by Host and
//    path). A case holds what was asked of the provider and what the app got (status, headers, length and
//    SHA-1 of the bytes, whether the body was whole). A Stalker portal is not here: it needs a portal.
//  - `remux`: the browser fallback's own computations (src/content/library/remux.ts), run as they are: the keyframes
//    read from ffprobe's text, the segments, the playlist, and the arguments ffmpeg is started with (ffmpeg and
//    ffprobe are not started: the calls are caught).
//
// Node hands on every header of an Xtream or M3U provider's; Rust those of provider_downloads.rs PASSED_ON, so not its
// cookies (`Set-Cookie`). That holds for every case and is not marked.
// `left`: Rust leaves the request to Node, for this reason (Node's answer is recorded all the same). `rust`: where
// Rust answers differently on purpose, and why. Nothing leaves this machine: the network is shut before anything of
// src/ is loaded, but for the stub; invented titles only; secrets made anew by each run.
// Run: node scripts/in-temp.mjs rust/tests/cases/gen-leftovers.ts
import crypto from "node:crypto";
import dns from "node:dns";
import fs from "node:fs";
import http from "node:http";
import module, { createRequire } from "node:module";
import net from "node:net";
import os from "node:os";
import path from "node:path";
import zlib from "node:zlib";
import { fileURLToPath } from "node:url";
import { promisify } from "node:util";

(globalThis as any).fetch = () => { throw new Error("a generator tried to reach the network"); };
const here = path.dirname(fileURLToPath(import.meta.url));
process.env.SQLITE_DB_PATH = fs.mkdtempSync(path.join(os.tmpdir(), "pc-gen-leftovers-"));
process.env.JWT_SECRET = crypto.randomBytes(24).toString("hex");
process.env.LOG_LEVEL = "fatal";
for (const name of ["HOME_NETWORK_STREAMS", "API_RETRIES", "API_TIMEOUT", "PORTALCAST_FRONT_TOKEN", "TRUSTED_PROXIES", "HTTP_PROXY", "HTTPS_PROXY", "ALL_PROXY", "http_proxy", "https_proxy", "all_proxy"]) delete process.env[name];

// ---- ffmpeg and ffprobe: caught, never started ---------------------------------------------------
const cp = createRequire(import.meta.url)("node:child_process");
let probeSays = "";
const spawned: [string, string[]][] = [];
cp.spawn = (name: string, args: string[]) => { spawned.push([name, args]); return { killed: false, stdout: null, stderr: null, on() {}, kill() {} }; };
cp.execFile = Object.assign(() => { throw new Error("not this way"), 0; }, {
  [promisify.custom]: () => Promise.resolve({ stdout: probeSays, stderr: "" }),
});
module.syncBuiltinESMExports();

// ---- the stand-in network -------------------------------------------------------------------------
const NAMES: Record<string, string[]> = {
  "tv.invalid": ["203.0.113.5"],
  "cdn.invalid": ["203.0.113.10"],
  "cdn2.invalid": ["203.0.113.12"],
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
interface Page { status?: number; headers?: [string, string][]; text?: string; n?: number; b64?: string; frame?: Frame; when?: Record<string, Page>; head?: Page }
const bodyOf = (p: Page) => p.text !== undefined ? Buffer.from(p.text) : p.b64 !== undefined ? Buffer.from(p.b64, "base64") : Buffer.from(Array.from({ length: p.n ?? 0 }, (_, i) => i % 251));
const sha1 = (b: Buffer) => crypto.createHash("sha1").update(b).digest("hex");

interface Payload { id?: string; series?: string; isSeries?: boolean; cmd?: string; path?: string; title?: string }
interface Case {
  name: string; method?: string; headers?: Record<string, string>; payload: Payload;
  how?: "unknown" | "none" | "twice" | "plain token" | "not an object";
  pages?: Record<string, Page>; left?: string; rust?: string;
  /** What Rust asks the provider, where it asks for a part Node cuts out itself: address and range. */
  asks?: [string, string | null][];
}
const H = (...headers: [string, string][]) => headers;
const MP4: [string, string] = ["Content-Type", "video/mp4"];
const TS: [string, string] = ["Content-Type", "video/mp2t"];
const HLS: [string, string] = ["Content-Type", "application/vnd.apple.mpegurl"];
const F = "http://cdn.invalid/movie/user/pass/7.mp4", f = "cdn.invalid/movie/user/pass/7.mp4";
const film = (page: Page) => ({ [f]: page });
const AMBER = { id: "7", cmd: F, title: "Amber Tide (2019)" };
const range = (r: string, more: Record<string, string> = {}) => ({ range: r, ...more });
const away = (location: string, status = 302): Page => ({ status, headers: [["Location", location]] });
const list = (...lines: string[]): Page => ({ headers: H(HLS), text: ["#EXTM3U", "#EXT-X-VERSION:3", ...lines, "#EXT-X-ENDLIST", ""].join("\n") });
const seg = (n: number, more: Page = {}): Page => ({ headers: H(TS), n, ...more });

const cases: Case[] = [
  { name: "a film whole", payload: AMBER, pages: film({ headers: H(MP4, ["Accept-Ranges", "bytes"], ["Content-Disposition", 'attachment; filename="Hindi / Excellent quality (1080).mp4"'], ["ETag", '"abc"'], ["Set-Cookie", "a=b"], ["Last-Modified", "Tue, 22 Dec 2026 10:00:00 GMT"]), n: 5000 }) },
  { name: "an episode", payload: { ...AMBER, isSeries: true, series: "3", title: "Harbour S01E02" }, pages: film({ headers: H(MP4), n: 3000 }) },
  { name: "no title: a film", payload: { id: "7", cmd: F }, pages: film({ headers: H(MP4), n: 300 }) },
  { name: "no title: an episode", payload: { id: "7", cmd: F, isSeries: true }, pages: film({ headers: H(MP4), n: 300 }) },
  { name: "a title with what a path is made of", payload: { ...AMBER, title: 'He said "hi" / <b>: x|y?*\\z\u0001\u001f' }, pages: film({ headers: H(MP4), n: 300 }), rust: "Rust leaves out more (control characters beyond 0x1f, direction marks) and sends the name twice, as filename*= too" },
  { name: "a title of spaces only", payload: { ...AMBER, title: "    " }, pages: film({ headers: H(MP4), n: 300 }) },
  { name: "a title with letters outside Latin-1", payload: { ...AMBER, title: "Zwölf – 映画" }, pages: film({ headers: H(MP4), n: 300 }), rust: "Node cannot write such a header and answers 500; Rust sends the file, the name as filename*=" },
  { name: "a title with a percent sign", payload: { ...AMBER, title: "100% Wolf" }, pages: film({ headers: H(MP4), n: 300 }), rust: "the plain name has an underscore for the percent sign; filename*= has it right" },
  { name: "with an origin", payload: AMBER, headers: { origin: "https://app.example.org" }, pages: film({ headers: H(MP4), n: 300 }) },
  { name: "the app's own headers stay here", payload: AMBER, headers: { "user-agent": "App/1", referer: "https://play.example.org/", cookie: "x=1", authorization: "Bearer abc", "x-forwarded-for": "198.51.100.7" }, pages: film({ headers: H(MP4), n: 300 }) },

  // The app's range is not passed on: hapi cuts what it asks for out of the whole file.
  ...["bytes=0-9", "bytes=1000-1999", "bytes=4990-", "bytes=-10", "bytes=0-99999", "bytes=1-2,5-6", "BYTES=5-6"].map((r): Case => ({ name: `range: ${r}`, payload: AMBER, headers: range(r), pages: film({ headers: H(MP4), n: 5000 }) })),
  ...["bytes=5000-", "bytes=9-3", "bytes=abc", "bytes=-0", "items=0-9"].map((r): Case => ({ name: `range: ${r}`, payload: AMBER, headers: range(r, { origin: "https://app.example.org" }), pages: film({ headers: H(MP4), n: 5000 }) })),
  { name: "range: a suffix longer than the film", payload: AMBER, headers: range("bytes=-9000"), pages: film({ headers: H(MP4), n: 5000 }), left: "range" },
  { name: "range: If-Range that matches nothing here", payload: AMBER, headers: range("bytes=0-9", { "if-range": '"abc"' }), pages: film({ headers: H(MP4, ["ETag", '"abc"']), n: 5000 }) },
  { name: "range: no length", payload: AMBER, headers: range("bytes=0-9"), pages: film({ headers: H(MP4), n: 5000, frame: "chunked" }) },
  { name: "range: the provider says 206 by itself", payload: AMBER, headers: range("bytes=0-9"), pages: film({ status: 206, headers: H(MP4, ["Content-Range", "bytes 0-4999/5000"]), n: 5000 }) },
  // A paused download that goes on: Rust asks the provider for the rest.
  ...((): Case[] => {
    const named: [string, string][] = [["ETag", '"abc"'], ["Last-Modified", "Tue, 22 Dec 2026 10:00:00 GMT"]];
    const whole: Page = { headers: H(MP4, ["Accept-Ranges", "bytes"], ...named), n: 5000 };
    const rest = (from = 1000): Page => ({ status: 206, headers: H(MP4, ["Accept-Ranges", "bytes"], ...named, ["Content-Range", `bytes ${from}-4999/5000`]), b64: bodyOf(whole).subarray(from).toString("base64") });
    const on = "bytes=1000-", get = `GET ${f}`;
    const one: Case["asks"] = [[get, on]], two: Case["asks"] = [[get, on], [get, null]];
    const resumed = (name: string, then: Page | null, asks: Case["asks"], more = {}): Case => ({ name: `resumed: ${name}`, payload: AMBER, headers: range(on, more), pages: film({ ...whole, ...(then ? { when: { [on]: then } } : {}) }), asks });
    return [
      resumed("the provider goes on there", rest(), one),
      resumed("it is still the same file", rest(), one, { "if-range": '"abc"' }),
      resumed("the provider knows no ranges", null, one, { "if-range": '"abc"' }),
      resumed("it is another file by now", null, one, { "if-range": '"old"' }),
      resumed("another file, and the provider goes on all the same", rest(), two, { "if-range": '"old"' }),
      resumed("the provider starts at the beginning", rest(0), two),
      resumed("the provider refuses the range", { status: 416, headers: H(["Content-Type", "text/html"]), text: "no" }, two),
    ];
  })(),
  { name: "HEAD", method: "HEAD", payload: AMBER, pages: film({ headers: H(MP4, ["Accept-Ranges", "bytes"]), n: 5000 }) },
  { name: "HEAD with a range", method: "HEAD", payload: AMBER, headers: range("bytes=0-9"), pages: film({ headers: H(MP4), n: 5000 }) },

  // What the provider answers.
  { name: "in chunks", payload: AMBER, pages: film({ headers: H(MP4), n: 70000, frame: "chunked" }) },
  { name: "until the connection ends", payload: AMBER, pages: film({ headers: H(MP4), n: 70000, frame: "close" }) },
  { name: "nothing in it", payload: AMBER, pages: film({ headers: H(MP4), n: 0 }) },
  { name: "cut", payload: AMBER, pages: film({ headers: H(MP4), n: 2000, frame: "cut" }) },
  { name: "no type", payload: AMBER, pages: film({ n: 1500 }) },
  { name: "type octet-stream, gzip accepted", payload: AMBER, headers: { "accept-encoding": "gzip, deflate" }, pages: film({ headers: H(["Content-Type", "application/octet-stream"]), n: 1500 }), rust: "hapi packs it (and drops the length and the ranges); Rust never packs a stream" },
  { name: "packed by the provider", payload: AMBER, pages: film({ headers: H(["Content-Type", "text/plain"], ["Content-Encoding", "gzip"]), b64: zlib.gzipSync("a film").toString("base64") }), left: "encoding" },
  ...[400, 403, 404, 429, 500, 503].map((status): Case => ({ name: `status ${status}, passed on with its page`, payload: AMBER, pages: film({ status, headers: H(["Content-Type", "text/html"]), text: "<h1>no</h1>" }) })),
  { name: "the link is no film", payload: { id: "7", cmd: "http://cdn.invalid/x" }, pages: { "cdn.invalid/x": { headers: H(["Content-Type", "text/plain"]), text: "x" } } },

  // The file's name ends like the link, or `mp4`.
  ...[["http://cdn.invalid/a/7.mkv", "an ending of 3"], ["http://cdn.invalid/a/7.webvtt", "an ending of 6"], ["http://cdn.invalid/a/stream", "no ending"], ["http://cdn.invalid/a/7.mp4?token=1.x&b=c.y", "a query with dots"], ["http://cdn.invalid/a.b/7", "a dot in a folder"], ["http://cdn.invalid/a/7.", "a dot at the end"]].map(([url, name]): Case => ({
    name: `link: ${name}`, payload: { id: "7", cmd: url, title: "T" }, pages: { [url.replace("http://", "").replace(/\?.*$/, (q) => q)]: { headers: H(MP4), n: 100 } },
    ...(name === "a dot in a folder" ? { rust: "Node takes `b/7` for an ending and sends a name with a slash; Rust: mp4" } : {}),
  })),

  // Redirects.
  { name: "302 to another host", payload: AMBER, pages: { [f]: away("http://cdn2.invalid/x/7.mp4?token=1"), "cdn2.invalid/x/7.mp4?token=1": { headers: H(MP4), n: 500 } } },
  { name: "302 to a path", payload: AMBER, pages: { [f]: away("/other/7.mp4", 301), "cdn.invalid/other/7.mp4": { headers: H(MP4), n: 500 } } },
  { name: "302 to a dead link", payload: AMBER, pages: { [f]: away("http://cdn2.invalid/gone"), "cdn2.invalid/gone": { status: 404, text: "gone" } } },
  { name: "302 to this machine", payload: AMBER, pages: film(away("http://127.0.0.1:3000/a.ts")), rust: "Node's error text names a code of its own; Rust says it could not be reached" },
  { name: "nobody there", payload: { id: "7", cmd: "http://dead.invalid/a.mp4" }, rust: "the detail names no code Rust can know" },

  // HLS: a playlist is sent as its segments, one file.
  { name: "a playlist", payload: { id: "7", cmd: "http://cdn.invalid/hls/a.m3u8", title: "Live Wire" }, pages: { "cdn.invalid/hls/a.m3u8": list("#EXTINF:6,", "s1.ts", "#EXTINF:6,", "s2.ts", "#EXTINF:3,", "http://cdn2.invalid/s3.ts"), "cdn.invalid/hls/s1.ts": seg(3000), "cdn.invalid/hls/s2.ts": seg(2000), "cdn2.invalid/s3.ts": seg(1000) } },
  { name: "a playlist, its query on every segment", payload: { id: "7", cmd: "http://cdn.invalid/hls/a.m3u8?token=1&x=2", isSeries: true }, pages: { "cdn.invalid/hls/a.m3u8?token=1&x=2": list("s1.ts", "s2.ts?own=1"), "cdn.invalid/hls/s1.ts?token=1&x=2": seg(500), "cdn.invalid/hls/s2.ts?own=1": seg(500) } },
  { name: "a choice of qualities", payload: { id: "7", cmd: "http://cdn.invalid/hls/a.m3u8" }, pages: { "cdn.invalid/hls/a.m3u8": list("#EXT-X-STREAM-INF:BANDWIDTH=1", "hi/b.m3u8", "#EXT-X-STREAM-INF:BANDWIDTH=2", "lo/b.m3u8"), "cdn.invalid/hls/hi/b.m3u8": list("#EXTINF:6,", "1.ts"), "cdn.invalid/hls/hi/1.ts": seg(700) } },
  { name: "a playlist with blank and padded lines", payload: { id: "7", cmd: "http://cdn.invalid/hls/a.m3u8" }, pages: { "cdn.invalid/hls/a.m3u8": { headers: H(HLS), text: "#EXTM3U\r\n\r\n  s1.ts  \r\n#EXTINF:1,\r\ns2.ts\r\n" }, "cdn.invalid/hls/s1.ts": seg(300), "cdn.invalid/hls/s2.ts": seg(300) } },
  { name: "a playlist that is not there", payload: { id: "7", cmd: "http://cdn.invalid/hls/a.m3u8" }, pages: {} },
  { name: "a playlist with no segments", payload: { id: "7", cmd: "http://cdn.invalid/hls/a.m3u8" }, pages: { "cdn.invalid/hls/a.m3u8": list("#EXTINF:6,") }, rust: "Node says it could not be reached; Rust: Unexpected error" },
  { name: "a segment that is not there: the file breaks off", payload: { id: "7", cmd: "http://cdn.invalid/hls/a.m3u8" }, pages: { "cdn.invalid/hls/a.m3u8": list("s1.ts", "s2.ts"), "cdn.invalid/hls/s1.ts": seg(800) } },
  { name: "HEAD of a playlist", method: "HEAD", payload: { id: "7", cmd: "http://cdn.invalid/hls/a.m3u8" }, pages: { "cdn.invalid/hls/a.m3u8": list("s1.ts"), "cdn.invalid/hls/s1.ts": seg(100) } },

  // The token.
  { name: "no cmd", payload: { id: "7", title: "T" } },
  { name: "neither id nor path", payload: { cmd: F } },
  { name: "a path and no id", payload: { path: "/api/proxy?t=x" }, left: "path", pages: {} },
  { name: "an id and a path", payload: { id: "7", path: "/api/proxy?t=x", cmd: F }, left: "path", pages: {} },
  { name: "an unknown token", how: "unknown", payload: AMBER, left: "token" },
  { name: "no token", how: "none", payload: AMBER, left: "token" },
  { name: "a token given twice", how: "twice", payload: AMBER, left: "token" },
  { name: "a stream token, not a download's", how: "plain token", payload: AMBER },
  { name: "a token that holds a number", how: "not an object", payload: AMBER, rust: "Node fails (500); Rust says the token is invalid" },
];

// ---- the remux functions ------------------------------------------------------------------------
async function remux() {
  const { keyframesFor, segmentsFor, playlistFor, segmentProcess } = await import("../../../src/content/library/remux");
  const keyframes: unknown[] = [];
  let id = 100;
  const stdouts: [string, string][] = [
    ["a few", "0.000,K_\n2.002,__\n6.006,K_\n"], ["windows lines", "1.0,K_\r\n7.5,K__\r\n"], ["none of them keyframes", "1.0,__\n2.0,__\n"],
    ["not available", "N/A,K_\n3.5,K_\n"], ["out of order", "9.5,K_\n0.5,K_\n4.25,K_\n"], ["rounded", "1.00049,K_\n2.0005,K_\n3.99951,K_\n7.12345,K_\n"],
    ["a negative one", "-0.0005,K_\n0.0,K_\n"], ["padded", " 4 ,K_\n"], ["an empty time", ",K_\n5,K_\n"], ["an exponent", "1e1,K_\n"],
    ["more fields", "1.5,K_,x\n"], ["no flags", "1.5\n"], ["nothing", ""], ["a time of a float", "0.1,K_\n0.30000000000000004,K_\n12.5004,K__\n"],
  ];
  for (const [name, stdout] of stdouts) {
    probeSays = stdout;
    const times = await keyframesFor({ id: id++, size: 1, keyframes: null, relPath: "x.mkv" } as any, "/library/film.mkv");
    keyframes.push({ name, stdout, times });
  }
  const sets: [string, number[], number | null][] = [
    ["every two seconds", Array.from({ length: 31 }, (_, i) => i * 2), 60], ["sparse", [0, 30, 60], 90], ["irregular", [0, 1.2, 5.9, 6.1, 6.2, 12.3, 12.4, 19, 25.5], 30], ["one", [0], null],
    ["not from zero", [1.5, 7.6, 14], 20], ["dense", Array.from({ length: 41 }, (_, i) => i * 0.5), 20], ["twice the same", [0, 0, 6, 6, 12, 12], 18], ["duration known, short", [0, 6, 12], 13],
    ["a tie in the sums", [0, 6.0625, 12.125], 18.1875], ["time of a film", [0, 5.005, 10.01, 15.015, 20.02, 25.025, 31.03], null],
  ];
  const segments: unknown[] = [];
  for (const [name, kf, duration] of sets) {
    const total = duration ?? kf[kf.length - 1] + 6;
    const segs = segmentsFor(kf, total);
    segments.push({ name, keyframes: kf, total, segments: segs, token: "aaaaaaaabbbbbbbbaaaaaaaabbbbbbbb", playlist: playlistFor(segs, "aaaaaaaabbbbbbbbaaaaaaaabbbbbbbb") });
  }
  const tracks: [string, unknown][] = [
    ["no tracks", []], ["no list", null], ["one track", [{ index: 1, codec: "ac3" }]], ["the second is the default", [{ index: 1, codec: "aac" }, { index: 2, codec: "ac3", default: true }]],
    ["none marked", [{ index: 3, codec: "dts", default: false }, { index: 4, codec: "aac" }]], ["two marked", [{ index: 5, default: true }, { index: 6, default: true }]],
  ];
  const processes: unknown[] = [];
  for (const [name, audioTracks] of tracks) {
    for (const seg of [{ start: 0, duration: 6.006 }, { start: 12.012, duration: 5.5 }, { start: 0.0625, duration: 6 }]) {
      spawned.length = 0;
      segmentProcess({ audioTracks } as any, "/library/film.mkv", seg);
      const [[name2, args]] = spawned;
      if (name2 !== "ffmpeg") throw new Error(name2);
      processes.push({ name: `${name}, from ${seg.start}`, audioTracks: audioTracks ?? [], segment: seg, args: args.map((a) => a.replace("/library/film.mkv", "$FILE")) });
    }
  }
  return { keyframes, segments, processes };
}

// ---- the downloads ------------------------------------------------------------------------------
async function downloads() {
  let pages: Record<string, Page> = {};
  let asked: { asked: string; headers: Record<string, string> }[] = [];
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
      const key = `${headers.host}${target}`;
      asked.push({ asked: `${method} ${key}`, headers });
      let page = pages[key] ?? { status: 404, headers: [["Content-Type", "text/plain"]], text: "no such page" };
      page = (headers.range && page.when?.[headers.range]) || page;
      if (method === "HEAD" && page.head) page = page.head;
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

  let appPort = 0;
  const connect = net.connect;
  const detour = (options: any, callback: any) => {
    if (typeof options !== "object" || options.port === appPort) return (connect as any)(options, callback);
    const host = options.host ?? options.hostname;
    const dead = (NAMES[host] ?? []).some((a) => DEAD.includes(a));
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

  const { initDB } = await import("../../../src/db");
  await initDB();
  const Hapi = await import("@hapi/hapi");
  const { serverConfig, initialConfig } = await import("../../../src/config/server");
  const { registerSecurityHeaders } = await import("../../../src/infra/webApp");
  const { registerHttpCaching } = await import("../../../src/infra/httpCaching");
  const { upstreamFacts } = await import("../../../src/infra/upstreamGuard");
  const { downloadRoutes } = await import("../../../src/routes/stalkerV2/downloads");
  const { mintDownloadToken } = await import("../../../src/services/downloadTokens");
  const tokens = await import("../../../src/services/StreamTokens");
  Object.assign(initialConfig, { providerType: "xtream", hostname: "tv.invalid", port: 80, https: false, m3uUrl: "", xmltvUrl: "" });

  const server = Hapi.server({ routes: serverConfig.routes, host: "127.0.0.1", port: 0 });
  server.route(downloadRoutes.filter((r) => r.path === "/api/v2/download"));
  registerHttpCaching(server);
  registerSecurityHeaders(server);
  await server.start();
  appPort = server.info.port as number;

  interface Answer { status: number; headers: Record<string, string>; stamp: string[]; body: Buffer; whole: boolean }
  const ask = (method: string, url: string, headers: Record<string, string>) => new Promise<Answer>((resolve, reject) => {
    const req = http.request({ host: "127.0.0.1", port: appPort, method, path: url, headers, agent: false }, (res) => {
      const chunks: Buffer[] = [];
      res.on("data", (c) => chunks.push(c));
      res.on("error", () => undefined);
      res.on("close", () => {
        const out: Record<string, string> = {}, stamp: string[] = [];
        for (const [k, v] of Object.entries(res.headers)) {
          if (["connection", "keep-alive", "transfer-encoding", "date"].includes(k)) continue;
          if (["x-iptv", "x-catalog-version", "x-home-version"].includes(k)) stamp.push(k); else out[k] = String(v);
        }
        resolve({ status: res.statusCode!, headers: out, stamp, body: Buffer.concat(chunks), whole: res.complete });
      });
    });
    req.on("error", reject);
    req.end();
  });
  const sleep = (ms: number) => new Promise((r) => setTimeout(r, ms));

  const out: unknown[] = [];
  for (const c of cases) {
    const clean: Payload = Object.fromEntries(Object.entries(c.payload).filter(([, v]) => v !== undefined));
    const token = c.how === "plain token" ? tokens.mintStreamToken(F, "viewer@example.org") : mintDownloadToken(clean, "viewer@example.org");
    const held = tokens.heldToken(token)!;
    if (c.how === "not an object") held.resource = "5";
    const { createdAt, lastSeen, id: _id, ...entry } = held as any;
    const t = c.how === "unknown" ? "f".repeat(32) : token;
    const url = c.how === "none" ? "/api/v2/download" : `/api/v2/download?t=${t}${c.how === "twice" ? `&t=${t}` : ""}`;
    pages = c.pages ?? {};
    asked = [];
    await sleep(5);
    const answer = await ask(c.method ?? "GET", url, c.headers ?? {});
    await sleep(c.name === "cut" || /breaks off/.test(c.name) ? 80 : 20);
    out.push({
      name: c.name, ...(c.method ? { method: c.method } : {}), ...(c.headers ? { headers: c.headers } : {}), ...(c.how ? { how: c.how } : {}),
      payload: clean, resource: held.resource, entry, pages,
      ...(c.asks ? { asks: c.asks } : {}), ...(c.left ? { left: c.left } : {}), ...(c.rust ? { rust: c.rust } : {}),
      answer: {
        status: answer.status, headers: answer.headers, stamped: answer.stamp.length > 0, length: answer.body.length, sha1: sha1(answer.body), whole: answer.whole,
        ...(answer.body.length < 400 && /json|text/.test(answer.headers["content-type"] ?? "") ? { text: answer.body.toString("utf8") } : {}),
      },
      asked,
    });
  }
  const head = { facts: upstreamFacts(), direct: true, home: true };
  return { head, cases: out };
}

async function main() {
  const { initDB } = await import("../../../src/db");
  await initDB();
  const remuxed = await remux();
  const downloaded = await downloads();
  const file = path.join(here, "leftovers.json");
  fs.writeFileSync(file, JSON.stringify({ names: NAMES, dead: DEAD, remux: remuxed, downloads: downloaded }, null, 1) + "\n");
  console.log(`leftovers.json: ${remuxed.keyframes.length} keyframe texts, ${remuxed.segments.length} lists, ${remuxed.processes.length} processes, ${downloaded.cases.length} downloads, ${fs.statSync(file).size} bytes`);
}

main().then(() => process.exit(0), (e) => { console.error(e); process.exit(1); });
