// Writes rust/tests/cases/live-portal.json: live channels of a Stalker portal (GET and HEAD /live.m3u8 and
// /player/{token}.ts) as Node answers them through hapi, for rust/crates/media/src/live_portal.rs.
//
// As gen-live.ts (its header says how scenarios, links and pages are written), with a portal: it answers
// the handshake and create_link itself, one link after the other (`links`), and a step's `linked` says
// what it was asked for. `next` is what it would answer from that step on. `active`: the channel the
// watchdog was told of. Segments are fetched ahead, so `asked` is in no order.
// `rust`: where Rust does better than Node on purpose, what it does instead, and why.
// Run: node scripts/in-temp.mjs rust/tests/cases/gen-live-portal.ts
import crypto from "crypto";
import dns from "dns";
import fs from "fs";
import http from "http";
import net from "net";
import os from "os";
import path from "path";
import zlib from "zlib";

process.env.SQLITE_DB_PATH = fs.mkdtempSync(path.join(os.tmpdir(), "pc-gen-live-portal-"));
process.env.JWT_SECRET = crypto.randomBytes(24).toString("hex");
process.env.LOG_LEVEL = "fatal";
process.env.TRUSTED_PROXIES = "private"; // the app's address comes in X-Forwarded-For
for (const name of ["HOME_NETWORK_STREAMS", "API_RETRIES", "API_TIMEOUT", "PORTALCAST_FRONT_TOKEN", "ALLOW_DIRECT_STREAMS"]) delete process.env[name];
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
  /** The app's address, when it is not at home. */
  ip?: string;
  /** Changes to the pages from here on. */
  pages?: Record<string, Page | null>;
  /** What the portal answers for a command from here on, one link after the other (the last one again and again; null: none, ten times). */
  links?: Record<string, (string | null)[]>;
  left?: boolean; identity?: boolean;
  /** Where Rust does better, by hand: what it asks the CDN and the portal instead, and what it answers.
   *  `nested`: the first link of the answer is the channel's own, for its playlist at this address. */
  rust?: { why: string; asked?: string[]; linked?: number; status?: number; text?: string; ok?: boolean; nested?: string };
}
interface Made { resource?: string; user?: string; how?: "foreign" | "ended"; more?: Record<string, unknown> }
interface Scenario { name: string; cmd?: string; links?: Record<string, (string | null)[]>; tokens?: Record<string, Made>; pages: Record<string, Page>; steps: Step[] }

const H = (...headers: [string, string][]) => headers;
const HLS: [string, string] = ["Content-Type", "application/vnd.apple.mpegurl"];
const TS: [string, string] = ["Content-Type", "video/mp2t"];
const GZ = { "accept-encoding": "gzip, deflate" };
const list = (text: string, more: Page = {}): Page => ({ headers: H(HLS), text, ...more });
const media = (first: number, count: number, name = "seg") => list(`#EXTM3U\n#EXT-X-VERSION:3\n#EXT-X-TARGETDURATION:4\n#EXT-X-MEDIA-SEQUENCE:${first}\n${Array.from({ length: count }, (_, i) => `#EXTINF:4,\n${name}${first + i}.ts\n`).join("")}`);
const segs = (dir: string, first: number, count: number, name = "seg") => Object.fromEntries(Array.from({ length: count }, (_, i) => [`${dir}${name}${first + i}.ts`, { headers: H(TS), n: 1000 + (first + i) % 1000 } as Page]));

const portal = { providerType: "stalker", hostname: "portal.invalid", port: 80, https: false, contextPath: "stalker_portal", m3uUrl: "", xmltvUrl: "" };
const P = "ffrt http://localhost/ch/71_";
/** The folder of a channel on the CDN, its link with token `t`, and the name that link goes by here. */
const D = (channel = 71) => `cdn.invalid/live/${channel}/`;
const L = (t: number | string, channel = 71) => `http://${D(channel)}index.m3u8?token=${t}`;
const M = (t: number | string, channel = 71) => `${D(channel)}index.m3u8?token=${t}`;
const V = (t: number | string, channel = 71) => `${D(channel)}mono.m3u8?token=${t}`;
const master = (t: number | string) => list(`#EXTM3U\n#EXT-X-STREAM-INF:BANDWIDTH=5000000,CODECS="avc1.4d401f,mp4a.40.2"\nmono.m3u8?token=${t}\n`);
const channel = (t: number | string, first = 100, count = 4, id = 71) => ({ [M(t, id)]: master(t), [V(t, id)]: media(first, count), ...segs(D(id), first, count + 6) });
const live = (more = "", token = "c", id = "7") => `/live.m3u8?t={${token}}&id=${id}&proxy=1${more}`;
const play = (link: number) => `/live.m3u8?t=LINK${link}&play=1&proxy=1`;
const S = (name: string, url: string, more: Partial<Step> = {}): Step => ({ name, url, ...more });
const NO: Page = { status: 403, headers: H(["Content-Type", "text/html"]), text: "<h1>403 Forbidden</h1>" };

/** The first look at a channel, twice: nothing is kept of a failure. */
const first = (name: string, pages: Record<string, Page>, links: (string | null)[] = [L(1)], more: Partial<Scenario> = {}): Scenario => ({
  name: `the first look: ${name}`, links: { [P]: links }, pages, steps: [S("asked", live()), S("asked again", live())], ...more,
});
const openIt = [S("the channel", live()), S("its playlist", play(0))];
const segment = (name: string, page: Page, more: Partial<Step> = {}): Scenario => ({
  name: `a segment: ${name}`, pages: { ...channel(1, 100, 1), [`${D()}seg100.ts`]: page }, steps: [...openIt, S("asked", "/player/LINK1.ts", more), S("asked again", "/player/LINK1.ts", { ...more, pages: undefined })],
});

const AUDIO = `#EXTM3U
#EXT-X-MEDIA:TYPE=AUDIO,GROUP-ID="a",NAME="English",URI="audio/en.m3u8?token=1"
#EXT-X-SESSION-KEY:METHOD=AES-128,URI="key.bin"
#EXT-X-STREAM-INF:BANDWIDTH=5000,AUDIO="a"
hd.m3u8?token=1\r
#EXT-X-STREAM-INF:BANDWIDTH=1000,AUDIO="a"\r
sd.m3u8?token=1\r
`;
const PARTS = `#EXTM3U
#EXT-X-MEDIA-SEQUENCE:20
#EXT-X-KEY:METHOD=AES-128,URI="http://cdn2.invalid/k?id=1",IV=0x1
#EXT-X-MAP:URI="init.mp4"
#EXT-X-KEY:METHOD=SAMPLE-AES,URI="skd://x"

#EXTINF:4,\r
/abs/a.ts?x=1\r
#EXTINF:4,
  http://cdn2.invalid/b.ts
nested/more.m3u8
 # not a tag
#EXT-X-PART:DURATION=1,URI="p1.mp4"
`;

const scenarios: Scenario[] = [
  {
    name: "an evening", pages: channel(1),
    steps: [
      ...openIt, S("the channel again: the same links", live()), S("its playlist again", play(0)),
      S("a part, honoured", "/player/LINK1.ts", { headers: { range: "bytes=0-4", "user-agent": "P", accept: "*/*" }, pages: { [`${D()}seg100.ts`]: { headers: H(TS), n: 1100, when: { "bytes=0-4": { status: 206, headers: H(TS, ["Content-Range", "bytes 0-4/1100"], ["Server", "nginx"], ["ETag", '"s"'], ["Accept-Ranges", "bytes"]), n: 5 } } } } }),
      S("a segment, and the next ahead", "/player/LINK1.ts", { headers: { "user-agent": "Player/1", accept: "video/*", referer: "https://play.example.org/", cookie: "a=b" } }), S("the next is there", "/player/LINK2.ts"), S("the first, shared", "/player/LINK1.ts"), S("without .ts", "/player/LINK3"),
      S("a refresh", play(0), { pages: { [V(1)]: media(102, 4) } }), S("a new segment", "/player/LINK5.ts"), S("the last one", "/player/LINK6.ts"), S("one no longer listed", "/player/LINK1.ts"),
      S("a part of one that is here", "/player/LINK2.ts", { headers: { range: "bytes=10-19" }, rust: { why: "it is cut out of the segment kept", asked: [] } }),
      S("a part past the end", "/player/LINK2.ts", { headers: { range: "bytes=9000-" }, rust: { why: "the segment is here", asked: [] } }),
      S("HEAD", live(), { method: "HEAD" }), S("HEAD of the playlist", play(0), { method: "HEAD" }), S("HEAD of a segment", "/player/LINK5.ts", { method: "HEAD" }), S("a TV", live(), { headers: { "user-agent": "Mozilla/5.0 (SMART-TV; Tizen 5.0)" } }), S("proxy=0", "/live.m3u8?t={c}&proxy=0"),
      S("another site, gzip", play(0), { headers: { origin: "https://app.example.org", ...GZ } }), S("play without the link", live("&play=1")), S("play=2", live("&play=2")), S("play twice", live("&play=1&play=1"), { left: true }),
    ],
  },
  {
    name: "the sequence starts again", pages: channel(1, 5000), links: { [P]: [L(1)] },
    steps: [
      ...openIt, S("a segment", "/player/LINK1.ts"), S("a jump ahead", play(0), { pages: { [V(1)]: media(5050, 3), ...segs(D(), 5050, 6) } }), S("one of before, still known", "/player/LINK2.ts"),
      S("a far jump", play(0), { pages: { [V(1)]: media(6000, 3), ...segs(D(), 6000, 6) } }), S("its segment", "/player/LINK8.ts"),
      S("one long gone", "/player/LINK3.ts", { rust: { why: "the playlist is read again, without a new link", asked: [`GET ${V(1)}`], linked: 0 } }),
      S("started again a little lower", play(0), { pages: { [V(1)]: media(5950, 3), ...segs(D(), 5950, 6) } }), S("one of before, above it", "/player/LINK9.ts", { rust: { why: "the playlist is read again, without a new link", asked: [`GET ${V(1)}`], linked: 0 } }),
      S("from 1 again", play(0), { pages: { [V(1)]: media(1, 3), ...segs(D(), 1, 6) } }), S("its first segment", "/player/LINK14.ts"), S("the next", "/player/LINK15.ts"), S("a refresh", play(0), { pages: { [V(1)]: media(2, 3) } }),
      S("one of before it started again", "/player/LINK12.ts", { rust: { why: "the playlist is read again, without a new link", asked: [`GET ${V(1)}`], linked: 0 } }),
      S("numbers of 16 digits", play(0), { pages: { [V(1)]: media(1734890000123456, 2), ...segs(D(), 1734890000123456, 4) } }), S("a segment of those", "/player/LINK18.ts"),
      S("no number at all", play(0), { pages: { [V(1)]: list("#EXTM3U\n#EXTINF:4,\nx0.ts\n"), [`${D()}x0.ts`]: { headers: H(TS), n: 70 } } }), S("the first of those", "/player/LINK20.ts"),
    ],
  },
  {
    name: "the link ran out", links: { [P]: [1, 2, 3, 4, 5, 6, 7, 8].map((n) => L(n)) }, pages: Object.assign({}, ...[1, 2, 3, 4, 5, 6, 7, 8].map((n) => channel(n, 99 + n))),
    steps: [
      ...openIt, S("403: a new link", play(0), { pages: { [V(1)]: NO, [M(1)]: NO } }), S("a segment", "/player/LINK5.ts"), S("the playlist by the new link", play(0)), S("the channel by the new link", live()),
      S("404: a new link", play(0), { pages: { [V(2)]: { status: 404, text: "gone" } } }), S("500: a new link", play(0), { pages: { [V(3)]: { status: 500, text: "x" } } }), S("empty: a new link", play(0), { pages: { [V(4)]: list("") } }),
      S("302 without a place: a new link", play(0), { pages: { [V(5)]: { status: 302, text: "" } } }), S("a page instead: a new link", play(0), { pages: { [V(6)]: { headers: H(["Content-Type", "text/html"]), text: "<html>\nbusy\n</html>" } } }),
      S("a note instead: a new link", play(0), { pages: { [V(7)]: { headers: H(["Content-Type", "application/json"]), text: '{"error":"max connections"}' } } }),
      S("a segment by that link", "/player/LINK9.ts"), S("cut off: no new link", play(0), { pages: { [V(8)]: { frame: "none" } } }),
    ],
  },
  {
    name: "the link ran out and there is no good one", links: { [P]: [L(1)] }, pages: channel(1),
    steps: [
      ...openIt, S("the portal gives none", play(0), { pages: { [V(1)]: NO }, links: { [P]: [null] } }),
      S("the new one is refused", play(0), { pages: { [M(2)]: NO }, links: { [P]: [L(2)] } }),
      S("the new one is empty", play(0), { pages: { [M(2)]: list("") } }), S("the new one fails", play(0), { pages: { [M(2)]: { status: 502, text: "bad" } } }),
      S("the new one lists nothing", play(0), { pages: { [M(2)]: list("#EXTM3U\n") } }), S("the new playlist is refused too", play(0), { pages: { [M(2)]: master(2), [V(2)]: NO } }),
      S("all is well again", play(0), { pages: channel(3, 120), links: { [P]: [L(3)] } }),
      S("a segment", "/player/LINK5.ts"),
    ],
  },
  {
    name: "the channel's own address is refused", links: { [P]: [1, 2, 3, 4, 5, 6, 7, 8, 9].map((n) => L(n)) }, pages: Object.assign({}, ...[1, 2, 3, 4, 5, 6, 7, 8, 9].map((n) => channel(n))),
    steps: [
      ...openIt, S("403: a new link", live(), { pages: { [M(1)]: NO, [V(1)]: NO } }), S("the playlist by it", play(0)), S("302 without a place", live(), { pages: { [M(2)]: { status: 302, text: "" } } }), S("301 without a place", live(), { pages: { [M(3)]: { status: 301, text: "" } } }),
      S("the playlist by that one", play(0)), S("404", live(), { pages: { [M(4)]: { status: 404, text: "gone" } } }), S("503", live(), { pages: { [M(5)]: { status: 503, text: "x" } } }), S("401", live(), { pages: { [M(6)]: { status: 401, text: "x" } } }), S("empty", live(), { pages: { [M(7)]: list("") } }),
      S("a page", live(), { pages: { [M(8)]: { headers: H(["Content-Type", "text/html"]), text: "<html>\nbusy\n</html>" } } }), S("the playlist after all that", play(0)), S("cut off", live(), { pages: { [M(9)]: { frame: "none" } } }),
      S("403, and the portal gives none", live(), { pages: { [M(9)]: NO }, links: { [P]: [null] } }),
      S("403, and again with a new link", live(), { pages: { [M(10)]: { status: 403, text: "no" } }, links: { [P]: [L(10)] } }), S("a page by the new link", live(), { pages: { [M(10)]: { text: "busy" } } }),
    ],
  },
  first("the portal gives no link", {}, [null]), first("404", { [M(1)]: { status: 404, text: "gone" } }), first("403", { [M(1)]: NO }), first("500", { [M(1)]: { status: 500, text: "x" } }), first("429", { [M(1)]: { status: 429, text: "slow" } }),
  first("no playlist in it", { [M(1)]: list("#EXTM3U\n#EXT-X-VERSION:3\n") }), first("a JSON object", { [M(1)]: { headers: H(["Content-Type", "application/json"]), text: '{"error":"max connections"}' } }), first("a JSON number", { [M(1)]: { text: "7" } }), first("cut off", { [M(1)]: { frame: "none" } }), first("302 without a place", { [M(1)]: { status: 302, text: "" } }),
  first("its playlist: 404", { [M(1)]: master(1) }), first("its playlist: 403", { [M(1)]: master(1), [V(1)]: NO }), first("its playlist: 500", { [M(1)]: master(1), [V(1)]: { status: 500, text: "x" } }), first("its playlist: nothing", { [M(1)]: master(1), [V(1)]: list("") }), first("its playlist: a page", { [M(1)]: master(1), [V(1)]: { text: "<html>\nbusy\n</html>" } }), first("a stream, no playlist", { [M(1)]: { headers: H(TS), n: 5000 } }),
  first("no http address", {}, ["rtmp://cdn.invalid/71"]), first("a command, not an address", channel(1), [`ffmpeg ${L(1)}`]), first("this machine", {}, ["http://127.0.0.1:3000/index.m3u8"]), first("nobody there", {}, ["http://dead.invalid/index.m3u8"]),
  first("packed", { ...channel(1), [M(1)]: { headers: H(HLS, ["Content-Encoding", "gzip"]), b64: zlib.gzipSync(master(1).text!).toString("base64") } }), first("in chunks, with a mark", { ...channel(1), [M(1)]: list(`﻿${master(1).text}`, { frame: "chunked" }) }),
  {
    name: "moved to the CDN", links: { [P]: ["http://portal.invalid/play/live.php?mac=00:1A&stream=71&extension=m3u8"] },
    pages: { "portal.invalid/play/live.php?mac=00:1A&stream=71&extension=m3u8": { status: 302, headers: H(["Location", "http://cdn.invalid/e/71.m3u8?s=1"]) }, "cdn.invalid/e/71.m3u8?s=1": list("#EXTM3U\n#EXT-X-SESSION-KEY:METHOD=AES-128,URI=\"k.bin\"\n#EXT-X-STREAM-INF:BANDWIDTH=1\n/hls/71/v.m3u8?s=1\n"), "portal.invalid/hls/71/v.m3u8?s=1": { status: 302, headers: H(["Location", "http://cdn.invalid/hls/71/v.m3u8?s=1"]) }, "cdn.invalid/hls/71/v.m3u8?s=1": list("#EXTM3U\n#EXT-X-MEDIA-SEQUENCE:8\n#EXT-X-MAP:URI=\"init.mp4\"\n#EXTINF:4,\nhttp://cdn2.invalid/8.ts\n#EXTINF:4,\n/hls/71/9.ts\n"), "cdn2.invalid/8.ts": { headers: H(TS), n: 800 }, "portal.invalid/hls/71/9.ts": { headers: H(TS), n: 900 } },
    steps: [S("the channel", live()), S("its playlist", play(1)), S("a segment", "/player/LINK3.ts"), S("the next", "/player/LINK4.ts"), S("again", play(1))],
  },
  {
    name: "two who watch, and one on the way", tokens: { a: { user: "a@example.org" }, m: { user: "a@example.org" } }, links: { [P]: [L(1), L(2)] }, pages: { ...channel(1), ...channel(2, 101) },
    steps: [
      ...openIt, S("the other's channel", live("", "a")), S("the other's playlist", play(5)), S("a segment", "/player/LINK1.ts"), S("the same for the other", "/player/LINK6.ts"),
      S("on the phone, away", live("", "m"), { ip: "198.51.100.7" }), S("its playlist", play(10), { ip: "198.51.100.7" }), S("its segment", "/player/LINK11.ts", { ip: "198.51.100.7" }), S("the link of home, away", play(5), { ip: "198.51.100.7" }), S("the segment of home, away", "/player/LINK6.ts", { ip: "198.51.100.7" }),
      S("the link ran out for one", play(0), { pages: { [V(1)]: NO, [M(1)]: NO } }), S("not for the other", play(5)), S("nor away", play(10), { ip: "198.51.100.7" }), S("a new segment", "/player/LINK15.ts"), S("shared", "/player/LINK16.ts"),
    ],
  },
  {
    name: "zapping", tokens: { d: { resource: "ffrt http://localhost/ch/72_" }, e: { resource: "http://localhost/ch/73_" } },
    links: { [P]: [L(1)], "ffrt http://localhost/ch/72_": [L(1, 72)], "http://localhost/ch/73_": [L(1, 73)] }, pages: { ...channel(1), ...channel(1, 700, 3, 72), ...channel(1, 50, 3, 73) },
    steps: [
      S("one", live()), S("two", live("", "d", "8")), S("three", live("", "e", "9")), S("its playlist", play(2)), S("its segment", "/player/LINK3.ts"), S("back to one", live()), S("its playlist", play(0)), S("its segment", "/player/LINK6.ts"), S("two again", live("", "d", "8")), S("its playlist", play(1)), S("its segment", "/player/LINK10.ts"), S("an id of another profile", live("", "e", "281474976710665")), S("no id", "/live.m3u8?t={e}&proxy=1"), S("id twice", live("&id=8"), { left: true }),
    ],
  },
  {
    name: "catch-up", links: { [P]: ["http://cdn.invalid/archive/71-1700000000-3600.m3u8?token=1", "http://cdn.invalid/archive/71.ts?token=2", null, L(1)] }, pages: channel(1),
    steps: [
      S("a programme of yesterday", live("&start_time=1700000000&end_time=1700003600")), S("one that is a file", live("&start_time=1700000000&end_time=1700003600")), S("none to be had", live("&start_time=1700000000&end_time=1700003600")), S("only a start: live", live("&start_time=1700000000")), S("HEAD", live("&start_time=1700000000&end_time=1700003600"), { method: "HEAD" }), S("no times", live("&start_time=x&end_time=y"), { left: true }), S("a start twice", live("&start_time=1&start_time=2&end_time=3"), { left: true }),
    ],
  },
  {
    name: "an audio playlist and two qualities", links: { [P]: [L(1)] }, pages: { [M(1)]: list(AUDIO), [`${D()}hd.m3u8?token=1`]: media(7, 3, "hd"), [`${D()}sd.m3u8?token=1`]: media(7, 3, "sd"), ...segs(D(), 7, 5, "hd"), ...segs(D(), 7, 5, "sd") },
    steps: [S("the channel", live(), { rust: { why: "the last quality is the one that plays, so it is the one looked at; the audio is found by the channel's link of the moment", nested: "http://cdn.invalid/live/71/audio/en.m3u8?token=1", asked: [`GET ${M(1)}`, `GET ${M(1)}`, `GET ${D()}sd.m3u8?token=1`] } }), S("its playlist: the last quality", play(2)), S("a segment", "/player/LINK3.ts"), S("the channel again", live(), { rust: { why: "the audio as before", nested: "http://cdn.invalid/live/71/audio/en.m3u8?token=1" } }), S("again", play(2))],
  },
  {
    name: "keys, parts and nested playlists", links: { [P]: [L(1)] }, pages: { [M(1)]: master(1), [V(1)]: list(PARTS), "cdn.invalid/abs/a.ts?x=1": { headers: H(TS), n: 500 }, "cdn2.invalid/b.ts": { headers: H(TS), n: 600 } },
    steps: [...openIt, S("again", play(0)), S("a segment", "/player/LINK3.ts"), S("on another host", "/player/LINK4.ts")],
  },
  {
    name: "after a restart", links: { [P]: [L(1)] }, pages: channel(1),
    tokens: { s: { resource: `${P}<_>101` }, x: { resource: `${P}<_>99` }, n: { resource: P }, w: { resource: `${P}<_>x` }, l: { resource: `${P}<_>101<_>hd.m3u8` } },
    steps: [S("a segment, nothing known", "/player/{s}.ts"), S("the playlist", live("&play=1")), S("one that is over", "/player/{x}.ts", { rust: { why: "the playlist is read again, without a new link", asked: [`GET ${V(1)}`], linked: 0 } }), S("a link to no segment", "/player/{n}.ts"), S("one without a number", "/player/{w}.ts"), S("another provider's", "/player/{l}.ts", { rust: { why: "it names a playlist of the channel's, which is not there", asked: [], status: 404, text: "Segment not found" } })],
  },
  { name: "after a restart, the portal away", links: { [P]: [null] }, tokens: { s: { resource: `${P}<_>101` } }, pages: {}, steps: [S("no link", "/player/{s}.ts"), S("the CDN away", "/player/{s}.ts", { links: { [P]: [L(1)] }, pages: { [M(1)]: { frame: "none" } } }), S("the channel refused", "/player/{s}.ts", { pages: { [M(1)]: NO } })] },
  {
    name: "tokens", tokens: { f: { how: "foreign" }, e: { how: "ended" } }, pages: channel(1),
    steps: [S("foreign", "/live.m3u8?t={f}&id=7"), S("ended", "/live.m3u8?t={e}"), S("foreign, a segment", "/player/{f}.ts"), S("ended, a segment", "/player/{e}.ts"), S("unknown", `/live.m3u8?t=${"f".repeat(32)}`, { left: true }), S("none", "/live.m3u8", { left: true })],
  },
  segment("404", { status: 404, headers: H(["Content-Type", "text/html"]), text: "gone" }), segment("403", NO), segment("500", { status: 500, text: "x" }), segment("cut off", { frame: "none" }), segment("cut", { headers: H(TS), n: 900, frame: "cut" }), segment("no type", { n: 50 }), segment("nothing in it", { headers: H(TS), n: 0 }), segment("in chunks", { headers: H(TS), n: 40000, frame: "chunked" }),
  segment("moved", { status: 302, headers: H(["Location", "http://cdn2.invalid/s.ts"]) }, { pages: { "cdn2.invalid/s.ts": { headers: H(TS), n: 1200 } } }), segment("octet-stream, gzip accepted", { headers: H(["Content-Type", "application/octet-stream"]), n: 3000 }, { headers: GZ, identity: true }), segment("a part of a missing one", { status: 404, text: "gone" }, { headers: { range: "bytes=0-4" } }),
  { name: "a segment: nobody there", pages: { ...channel(1), [V(1)]: list("#EXTM3U\n#EXTINF:4,\nhttp://dead.invalid/1.ts\n") }, steps: [...openIt, S("asked", "/player/LINK1.ts")] },
  { name: "a segment: no address", pages: { ...channel(1), [V(1)]: list("#EXTM3U\n#EXTINF:4,\nhttp://\n") }, steps: [...openIt, S("asked", "/player/LINK1.ts")] },
];

const sha1 = (b: Buffer) => crypto.createHash("sha1").update(b).digest("hex");

async function main() {
  // The waits before a retry, cut to nothing.
  const waits: number[] = [];
  const later = globalThis.setTimeout;
  (globalThis as any).setTimeout = (fn: any, ms?: number, ...args: any[]) => {
    if (ms && ms >= 1000 && /httpClient\.ts|cmdPlayer\.ts/.test(new Error().stack ?? "")) { waits.push(ms); return later(fn, 0, ...args); }
    return later(fn, ms, ...args);
  };

  let pages: Record<string, Page> = {};
  let asked: { asked: string; headers: Record<string, string> }[] = [];
  /** What the portal answers per command, and what it was asked for. */
  let links: Record<string, (string | null)[]> = {};
  let linked: { cmd: string; start?: string; end?: string }[] = [];
  let tries = 0;
  /** create_link and the handshake, as a portal answers them. */
  const portalAnswer = (query: URLSearchParams): Page => {
    const json = (js: unknown): Page => ({ headers: H(["Content-Type", "text/javascript;charset=UTF-8"]), text: JSON.stringify({ js }) });
    const action = query.get("action");
    if (action === "handshake") return json({ token: crypto.randomBytes(8).toString("hex"), random: "r" });
    if (action === "get_profile") return json({ id: 1, status: 0 });
    if (action !== "create_link") return json([]);
    const cmd = query.get("cmd")!, waiting = links[cmd] ?? [null];
    if (tries === 0) linked.push({ cmd, ...(query.get("start_time") ? { start: query.get("start_time")!, end: query.get("end_time")! } : {}) });
    const url = waiting[0];
    // None: Node asks ten times, which is once for whoever asks Node.
    tries = url === null && tries < 9 ? tries + 1 : 0;
    if (tries === 0 && waiting.length > 1) waiting.shift();
    return json({ id: "71", cmd: url ?? "" });
  };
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
      const isPortal = key.startsWith("portal.invalid/stalker_portal/server/load.php?");
      if (!isPortal) asked.push({ asked: `${method} ${key}`, headers });
      let page = isPortal ? portalAnswer(new URLSearchParams(target.split("?")[1])) : pages[key] ?? { status: 404, headers: [["Content-Type", "text/plain"]], text: "no such page" };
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
  const { stalkerApi, addressAlone } = await import("../../../src/providers/stalker");
  const tokens = await import("../../../src/services/StreamTokens");
  const { streamTracker } = await import("../../../src/services/StreamTracker");
  const { StreamFailure } = await import("../../../src/models/StreamFailure");
  const { SecurityEvent } = await import("../../../src/models/SecurityEvent");
  const { setLogBroadcaster } = await import("../../../src/infra/logger");
  let active: string[] = [];
  (stalkerApi as any).setActiveChannel = (id: string) => { active.push(id); };

  const server = Hapi.server({ routes: serverConfig.routes, host: "127.0.0.1", port: 0 });
  server.route(liveRoutes);
  registerHttpCaching(server);
  registerSecurityHeaders(server);
  let log: string[] = [];
  setLogBroadcaster((_level, message) => { if (/^(\[live\]|\[Player\]|Sequence Out|Failed to refresh|Refreshed)/.test(message)) log.push(message); });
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
  /** The headers sent to the CDN, each set once: steps name them by their number. */
  const sent: string[] = [];
  const numberOf = (headers: Record<string, string>) => {
    const text = JSON.stringify(headers), at = sent.indexOf(text);
    return at < 0 ? sent.push(text) - 1 : at;
  };
  let total = 0, left = 0;
  for (const [i, sc] of scenarios.entries()) {
    Object.assign(initialConfig, portal);
    const cmd = sc.cmd ?? P;
    links = JSON.parse(JSON.stringify(sc.links ?? { [cmd]: [L(1)] }));
    linked = []; tries = 0;
    const itemId = String(i + 1);
    const about = { kind: "live", label: `Channel ${itemId}`, category: "News", itemType: "live", itemId, profileId: 3, resolve: { cmd } } as any;
    const made: Record<string, Made> = { c: {}, ...sc.tokens };
    const ids: Record<string, string> = {};
    // A user of its own: links are reused per user, and segments shared per channel.
    const user = `viewer${itemId}@example.org`;
    for (const [name, m] of Object.entries(made)) {
      ids[name] = tokens.mintStreamToken(m.resource ?? cmd, m.user ?? user, undefined, about);
      const held = tokens.heldToken(ids[name])!;
      if (m.how === "foreign") held.firstIp = "203.0.113.77";
      if (m.how === "ended") held.lastSeen = 0;
    }
    pages = { ...sc.pages };
    const named: string[] = [];
    const steps: string[] = [];
    for (const s of sc.steps) {
      for (const [k, page] of Object.entries(s.pages ?? {})) if (page) pages[k] = page; else delete pages[k];
      Object.assign(links, JSON.parse(JSON.stringify(s.links ?? {})));
      // As the side that asks the portal gives them on: without a player's name.
      const next = Object.fromEntries(Object.entries(links).map(([cmd, all]) => [cmd, all.map((link) => link && addressAlone(link))]));
      const url = s.url.replace(/\{(\w)\}/g, (_, n) => ids[n]).replace(/LINK(\d+)/g, (_, n) => { if (!named[n]) throw new Error(`${sc.name}: ${s.name}: no link ${n}`); return named[n]; });
      const run = async (headers: Record<string, string>) => {
        await StreamFailure.destroy({ where: {} });
        await StreamFailure.create({ profileId: 3, itemType: "live", itemId, failureCount: 1, attemptTokens: ["earlier"] } as any);
        asked = []; linked = []; active = []; log = []; waits.length = 0;
        (streamTracker as any).sessions.clear();
        const events = Number(await SecurityEvent.count());
        const answer = await ask(s.method ?? "GET", url, { ...headers, ...(s.ip ? { "x-forwarded-for": s.ip } : {}) });
        await sleep(/cut/.test(sc.name) ? 80 : 25);
        const isShady = /^foreign|^unknown/.test(s.name) && url.startsWith("/live") || /^foreign/.test(s.name) || /away$/.test(s.name) && /link|segment/.test(s.name);
        if (isShady) for (let n = 0; n < 60 && Number(await SecurityEvent.count()) === events; n++) await sleep(100);
        const fresh = (await SecurityEvent.findAll({ offset: events, limit: 10, order: [["id", "ASC"]], raw: true })) as any[];
        const row: any = await StreamFailure.findOne({ where: { itemType: "live", itemId }, raw: true });
        const made: unknown[] = [];
        const isText = /mpegurl|json|html/.test(answer.headers["content-type"] ?? "") && !answer.headers["content-range"];
        const enc = answer.headers["content-encoding"];
        const body = enc === "gzip" ? zlib.gunzipSync(answer.body) : answer.body;
        const numbered = (from: string) => from.replace(/(\?t=|\/player\/)([0-9a-f]{32})/g, (_, before: string, link: string) => {
          let at = named.indexOf(link);
          if (at < 0) {
            at = named.push(link) - 1;
            const { resource, userLabel, label, itemId, part, brief, stable, network } = tokens.heldToken(link)!;
            made.push({ resource, userLabel, label, itemId, part, brief, stable, network });
          }
          return `${before}LINK${at}`;
        });
        const text = isText ? numbered(body.toString("utf8")) : undefined;
        const kept: Record<string, string> = { ...answer.headers };
        delete kept.date;
        if (kept.location) kept.location = numbered(kept.location);
        return {
          answer: { status: answer.status, headers: kept, stamped: answer.stamp.length > 0, length: body.length, whole: answer.whole, ...(text !== undefined ? { text } : { sha1: sha1(body) }) },
          ...(made.length ? { made } : {}), asked: asked.map(({ asked, headers: { host, connection, ...headers } }) => ({ asked, headers: numberOf(headers) })).sort((a, b) => (a.asked < b.asked ? -1 : a.asked > b.asked ? 1 : 0)), linked, active,
          touches: streamTracker.list().map((t) => ({ type: t.type, ip: t.ip, resource: t.resource, user: t.user, kind: t.kind, label: t.label, category: t.category })),
          counted: row.failureCount === 0 ? { ok: true } : row.failureCount > 1 ? { ok: false, status: row.lastStatus, error: row.lastError, host: row.upstreamHost } : null,
          ...(fresh.length ? { events: fresh.map((e) => ({ kind: e.kind, path: e.path.replace(/[0-9a-f]{32}/, "TOKEN"), detail: e.detail })) } : {}),
          log: log.map((l) => l.replace(/ECONNREFUSED .*?(?=\)|$)/, "ECONNREFUSED").replace(/\/player\/[0-9a-f]{32}/, "/player/TOKEN")),
        };
      };
      const step: any = { name: s.name, url: s.url, method: s.method, headers: s.headers, ip: s.ip, pages: s.pages, next, rust: s.rust };
      if (s.left) {
        const { answer } = await run(s.headers ?? {});
        steps.push(JSON.stringify({ ...step, left: true, answer: { status: answer.status } }));
        left++;
      } else if (s.identity) {
        const first = await run(s.headers ?? {});
        const { "accept-encoding": _, ...plain } = s.headers ?? {};
        const second = await run(plain);
        steps.push(JSON.stringify({ ...step, ...second, asked: first.asked, counted: first.counted }));
      } else {
        steps.push(JSON.stringify({ ...step, ...(await run(s.headers ?? {})) }));
      }
      total++;
    }
    out.push(`{"head":${JSON.stringify({ name: sc.name, facts: upstreamFacts(), direct: false, home: true, cmd, user, meta: about, tokens: made, pages: sc.pages })},"steps":[\n${steps.join(",\n")}]}`);
    // The next scenario's channel may have the same address: its segments are its own.
    clearSegments();
  }
  const file = path.join(here, "live-portal.json");
  fs.writeFileSync(file, `{"names":${JSON.stringify(NAMES)},"dead":${JSON.stringify(DEAD)},"sent":[${sent.join(",")}],\n"scenarios":[\n${out.join(",\n")}]}\n`);
  console.log(`live-portal.json: ${scenarios.length} channels, ${total} requests, ${left} left to Node, ${fs.statSync(file).size} bytes`);
}

main().then(() => process.exit(0), (e) => { console.error(e); process.exit(1); });
