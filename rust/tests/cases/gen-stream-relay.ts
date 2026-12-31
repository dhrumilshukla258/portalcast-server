// Writes rust/tests/cases/stream-relay.json: the byte relays (GET and HEAD /api/proxy/stream and
// /api/proxy) as Node answers them through hapi, with its security headers and answer stamp, for
// rust/crates/net/src/stream_relay.rs and stream_playlist.rs. Each case holds both sides: what the server
// asked of the provider (method, address, every header) and what the app got (status, headers,
// bytes, whether the body was whole), with what was counted ("Now watching", played or failed,
// security events), the lines logged, and the links a playlist was given.
//
// The network is a stand-in: names come from NAMES, and every connection Node makes, whatever
// address it checked, ends at one small stub on this machine, which answers from the case's
// `pages` (by Host and path) with exactly the bytes and the framing the page says. An address in
// DEAD refuses the connection. The app is a plain HTTP client on a real connection to hapi, so
// chunks, cut bodies and an app that leaves are as they are on the wire.
//
// A page's body is `text`, or `n` bytes of a pattern (byte i is i % 251). `frame`: "length" (the
// default), "chunked", "close" (no length: ends with the connection), "cut" (100 bytes short), "cut
// chunk", "none" (nothing at all: the connection closes). `when` holds the page for a Range, `head`
// the one for HEAD.
//
// `left`: Rust leaves the request to Node. `identity`: Node compresses the relayed bytes for this
// app; Rust never does, and answers as Node answers the same app without gzip (recorded).
// `bare`: an error page the provider packed; Node unpacks it, Rust answers without it.
// Byte streams: Node offers codings to the provider, Rust asks for `identity` (as both do for keys).
// Waiting before a retry (streaming/httpClient.ts) is cut to nothing, the times are recorded.
// Run: node scripts/in-temp.mjs rust/tests/cases/gen-stream-relay.ts
import crypto from "crypto";
import dns from "dns";
import fs from "fs";
import http from "http";
import net from "net";
import os from "os";
import path from "path";
import zlib from "zlib";

process.env.SQLITE_DB_PATH = fs.mkdtempSync(path.join(os.tmpdir(), "pc-gen-relay-"));
process.env.JWT_SECRET = crypto.randomBytes(24).toString("hex");
process.env.LOG_LEVEL = "fatal";
for (const name of ["HOME_NETWORK_STREAMS", "API_RETRIES", "API_TIMEOUT", "PORTALCAST_FRONT_TOKEN", "TRUSTED_PROXIES"]) delete process.env[name];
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

interface Meta { kind?: string; label?: string; category?: string; itemType?: string; itemId?: string; hideable?: boolean; attemptId?: string; part?: string; brief?: boolean; variant?: string; resolve?: object }
interface Case {
  name: string; method?: string; path?: string; more?: string; headers?: Record<string, string>;
  resource: string; referer?: string; meta?: Meta; how?: "foreign" | "ended" | "unknown" | "none" | "twice";
  pages?: Record<string, Page>; left?: boolean; identity?: boolean; bare?: boolean;
  /** The app leaves after this many bytes. */
  leaves?: number;
  /** Played before (one request first, not recorded). */
  played?: boolean;
}
interface Scenario { name: string; provider: Record<string, unknown>; home?: boolean; cases: Case[] }

const TS: [string, string] = ["Content-Type", "video/mp2t"];
const MP4: [string, string] = ["Content-Type", "video/mp4"];
const HLS: [string, string] = ["Content-Type", "application/vnd.apple.mpegurl"];
const H = (...headers: [string, string][]) => headers;
const away = (location: string, status = 302): Page => ({ status, headers: [["Location", location]] });
const GZ = { "accept-encoding": "gzip, deflate" };
const MEDIA = { "accept-encoding": "identity;q=1, *;q=0" };
const range = (r: string, more: Record<string, string> = {}) => ({ range: r, ...more });

const F = "http://cdn.invalid/movie/user/pass/7.mp4";
const f = "cdn.invalid/movie/user/pass/7.mp4";
const SEG = "http://cdn.invalid/hls/a/seg-1.ts";
const seg = "cdn.invalid/hls/a/seg-1.ts";
const film = (page: Page) => ({ [f]: page });
const part = (from: number, to: number, all: number, more: Page = {}): Page => ({
  status: 206, headers: H(MP4, ["Content-Range", `bytes ${from}-${to}/${all}`], ["Accept-Ranges", "bytes"]), n: to - from + 1, ...more,
});

const streams: Case[] = [
  { name: "a film whole", resource: F, pages: film({ headers: H(MP4, ["Accept-Ranges", "bytes"], ["Last-Modified", "Tue, 22 Dec 2026 10:00:00 GMT"], ["ETag", '"abc"'], ["Server", "nginx"], ["Set-Cookie", "a=b"], ["X-Upstream", "10.1.1.1"], ["Date", "Tue, 22 Dec 2026 11:00:00 GMT"], ["Cache-Control", "max-age=60"]), n: 5000 }) },
  { name: "a segment", resource: SEG, pages: { [seg]: { headers: H(TS), n: 3000 } } },
  // hapi hands on every header of the provider's; Rust only those a player reads (stream_relay.rs KEPT).
  { name: "what the provider says of itself", resource: SEG, pages: { [seg]: { headers: H(TS, ["Via", "1.1 edge.invalid"], ["Link", "<http://cdn.invalid/x>; rel=canonical"], ["Content-Location", "http://cdn.invalid/user/pass/1.ts"], ["Alt-Svc", 'h3=":443"'], ["Vary", "Accept-Encoding"], ["Expires", "Tue, 22 Dec 2026 12:00:00 GMT"], ["Age", "5"], ["Content-Disposition", 'attachment; filename="a.ts"'], ["Access-Control-Allow-Origin", "http://cdn.invalid"], ["Access-Control-Allow-Credentials", "true"]), n: 300 } } },
  { name: "varies with everything", resource: SEG, pages: { [seg]: { headers: H(TS, ["Vary", "*"]), n: 300 } } },
  { name: "with an origin", resource: SEG, headers: { origin: "https://app.example.org" }, pages: { [seg]: { headers: H(TS), n: 300 } } },
  { name: "a referer kept in the token", resource: SEG, referer: "http://page.invalid/x", pages: { [seg]: { headers: H(TS), n: 300 } } },
  { name: "the app's own headers stay here", resource: SEG, headers: { "user-agent": "Player/1", referer: "https://play.example.org/", accept: "video/*", cookie: "x=1", "x-forwarded-for": "198.51.100.7", "if-none-match": '"zz"' }, pages: { [seg]: { headers: H(TS), n: 300 } } },
  { name: "more in the query", resource: SEG, more: "&m3u8=1&x=%20a", pages: { [seg]: { headers: H(TS), n: 300 } } },

  // Ranges the provider honours.
  { name: "range: first bytes", resource: F, headers: range("bytes=0-1"), pages: film({ when: { "bytes=0-1": part(0, 1, 5000) } }) },
  { name: "range: from the start", resource: F, headers: range("bytes=0-", MEDIA), pages: film({ when: { "bytes=0-": part(0, 4999, 5000) } }) },
  { name: "range: the middle", resource: F, headers: range("bytes=1000-1999"), pages: film({ when: { "bytes=1000-1999": part(1000, 1999, 5000) } }) },
  { name: "range: the end", resource: F, headers: range("bytes=-100"), pages: film({ when: { "bytes=-100": part(4900, 4999, 5000) } }) },
  { name: "range: past the end", resource: F, headers: range("bytes=9000-"), pages: film({ when: { "bytes=9000-": { status: 416, headers: H(["Content-Type", "text/html"], ["Content-Range", "bytes */5000"]), text: "<h1>416</h1>" } } }) },
  { name: "range: bad, passed on as it is", resource: F, headers: range("bytes=abc"), pages: film({ when: { "bytes=abc": { status: 400, headers: H(["Content-Type", "text/plain"]), text: "bad" } } }) },
  { name: "range: a 206 in chunks", resource: F, headers: range("bytes=0-999"), pages: film({ when: { "bytes=0-999": part(0, 999, 5000, { frame: "chunked" }) } }) },
  { name: "range: an octet-stream 206, gzip accepted", resource: F, headers: range("bytes=0-1999", GZ), pages: film({ when: { "bytes=0-1999": part(0, 1999, 5000, { headers: H(["Content-Type", "application/octet-stream"], ["Content-Range", "bytes 0-1999/5000"]) }) } }) },
  { name: "range: with If-Range", resource: F, headers: range("bytes=0-9", { "if-range": '"abc"' }), pages: film({ when: { "bytes=0-9": part(0, 9, 5000) } }) },

  // Ranges the provider ignores: hapi cuts them out of a 200 with a length.
  ...["bytes=0-9", "bytes=1000-1999", "bytes=4990-", "bytes=-10", "bytes=0-", "bytes=0-99999", "bytes=1-2,5-6", "bytes=1-2,3-9", "BYTES=5-6"].map((r): Case => ({ name: `ignored: ${r}`, resource: F, headers: range(r), pages: film({ headers: H(MP4), n: 5000 }) })),
  ...["bytes=5000-", "bytes=9-3", "bytes=abc", "bytes=-0", "items=0-9"].map((r): Case => ({ name: `ignored: ${r}`, resource: F, headers: range(r, { origin: "https://app.example.org" }), pages: film({ headers: H(MP4), n: 5000 }) })),
  { name: "ignored: a suffix longer than the film", resource: F, headers: range("bytes=-9000"), pages: film({ headers: H(MP4), n: 5000 }), left: true },
  { name: "ignored, If-Range that matches", resource: F, headers: range("bytes=0-9", { "if-range": '"abc"' }), pages: film({ headers: H(MP4, ["ETag", '"abc"']), n: 5000 }) },
  { name: "ignored, If-Range that does not", resource: F, headers: range("bytes=0-9", { "if-range": '"old"' }), pages: film({ headers: H(MP4, ["ETag", '"abc"']), n: 5000 }) },
  { name: "ignored, no length", resource: F, headers: range("bytes=0-9"), pages: film({ headers: H(MP4), n: 5000, frame: "chunked" }) },
  { name: "ignored, says it takes none", resource: F, headers: range("bytes=10-19"), pages: film({ headers: H(MP4, ["Accept-Ranges", "none"]), n: 5000 }) },

  // Conditions: hapi answers them itself from the provider's tag and date.
  { name: "If-None-Match that matches", resource: F, headers: { "if-none-match": '"x", "abc"' }, pages: film({ headers: H(MP4, ["ETag", '"abc"'], ["Accept-Ranges", "bytes"]), n: 5000 }) },
  { name: "If-None-Match that does not", resource: F, headers: { "if-none-match": 'W/"abc"', "if-modified-since": "Tue, 22 Dec 2026 10:00:00 GMT" }, pages: film({ headers: H(MP4, ["ETag", '"abc"'], ["Last-Modified", "Tue, 22 Dec 2026 10:00:00 GMT"]), n: 500 }) },
  { name: "If-Modified-Since, the same", resource: F, headers: { "if-modified-since": "Tue, 22 Dec 2026 10:00:00 GMT" }, pages: film({ headers: H(MP4, ["Last-Modified", "Tue, 22 Dec 2026 10:00:00 GMT"]), n: 500 }) },
  { name: "If-Modified-Since, older", resource: F, headers: { "if-modified-since": "Mon, 21 Dec 2026 10:00:00 GMT" }, pages: film({ headers: H(MP4, ["Last-Modified", "Tue, 22 Dec 2026 10:00:00 GMT"]), n: 500 }) },
  { name: "If-Modified-Since, not an HTTP date", resource: F, headers: { "if-modified-since": "2026-12-22" }, pages: film({ headers: H(MP4, ["Last-Modified", "Tue, 22 Dec 2026 10:00:00 GMT"]), n: 500 }), left: true },
  { name: "a condition on a part", resource: F, headers: range("bytes=0-9", { "if-none-match": '"abc"' }), pages: film({ when: { "bytes=0-9": part(0, 9, 5000, { headers: H(MP4, ["ETag", '"abc"'], ["Content-Range", "bytes 0-9/5000"]) }) } }) },

  // HEAD.
  { name: "HEAD", method: "HEAD", resource: F, pages: film({ headers: H(MP4, ["Accept-Ranges", "bytes"]), n: 5000 }) },
  { name: "HEAD with a range", method: "HEAD", resource: F, headers: range("bytes=0-9"), pages: film({ headers: H(MP4), n: 5000 }) },
  { name: "HEAD, a part", method: "HEAD", resource: F, headers: range("bytes=0-9"), pages: film({ when: { "bytes=0-9": part(0, 9, 5000) } }) },
  { name: "HEAD, no length", method: "HEAD", resource: F, pages: film({ headers: H(MP4), n: 5000, frame: "chunked" }) },
  { name: "HEAD, 404", method: "HEAD", resource: F, pages: film({ status: 404, headers: H(["Content-Type", "text/html"]), text: "gone" }) },

  // Framing.
  { name: "in chunks", resource: SEG, pages: { [seg]: { headers: H(TS), n: 70000, frame: "chunked" } } },
  { name: "until the connection ends", resource: SEG, pages: { [seg]: { headers: H(TS), n: 70000, frame: "close" } } },
  { name: "nothing in it", resource: SEG, pages: { [seg]: { headers: H(TS), n: 0 } } },
  { name: "cut", resource: SEG, pages: { [seg]: { headers: H(TS), n: 2000, frame: "cut" } } },
  { name: "cut in chunks", resource: SEG, pages: { [seg]: { headers: H(TS), n: 2000, frame: "cut chunk" } } },
  { name: "cut after the part asked for", resource: F, headers: range("bytes=0-9"), pages: film({ headers: H(MP4), n: 2000, frame: "cut" }) },
  { name: "closed without an answer", resource: SEG, pages: { [seg]: { frame: "none" } } },

  // Content types.
  ...["application/octet-stream", "video/x-matroska", "VIDEO/MP4", "binary/octet-stream", "text/vtt", "text/plain;charset=ISO-8859-1", "text/plain;", "application/json", "video/mp4; codecs=\"avc1\"", "audio/aac", "application/x-mpegURL", "image/jpeg"].map((t): Case => ({ name: `type ${t}`, resource: SEG, pages: { [seg]: { headers: H(["Content-Type", t]), n: 1500 } } })),
  { name: "no type", resource: SEG, pages: { [seg]: { n: 1500 } } },
  { name: "type octet-stream, small, gzip accepted", resource: SEG, headers: GZ, pages: { [seg]: { headers: H(["Content-Type", "application/octet-stream"]), n: 1000 } } },
  { name: "type octet-stream, gzip accepted", resource: SEG, headers: GZ, pages: { [seg]: { headers: H(["Content-Type", "application/octet-stream"]), n: 1500 } }, identity: true },
  { name: "type octet-stream, gzip accepted, a range ignored", resource: SEG, headers: range("bytes=0-9", GZ), pages: { [seg]: { headers: H(["Content-Type", "application/octet-stream"]), n: 1500 } }, identity: true },
  { name: "type text/vtt, gzip accepted, no length", resource: SEG, headers: GZ, pages: { [seg]: { headers: H(["Content-Type", "text/vtt"]), n: 1500, frame: "chunked" } }, identity: true },
  { name: "video/mp2t, gzip accepted", resource: SEG, headers: GZ, pages: { [seg]: { headers: H(TS), n: 1500 } } },
  { name: "packed by the provider", resource: SEG, pages: { [seg]: { headers: H(["Content-Type", "text/vtt"], ["Content-Encoding", "gzip"]), b64: zlib.gzipSync("WEBVTT\n\n").toString("base64"), frame: "chunked" } }, left: true },
  { name: "an error page packed by the provider", resource: SEG, bare: true, pages: { [seg]: { status: 403, headers: H(["Content-Type", "text/html"], ["Content-Encoding", "gzip"]), b64: zlib.gzipSync("<h1>no</h1>").toString("base64"), frame: "chunked" } } },
  { name: "an error page packed with br", resource: SEG, bare: true, pages: { [seg]: { status: 503, headers: H(["Content-Type", "text/html"], ["Content-Encoding", "br"]), b64: zlib.brotliCompressSync("<h1>no</h1>").toString("base64"), frame: "chunked" } } },
  { name: "encoding identity", resource: SEG, pages: { [seg]: { headers: H(TS, ["Content-Encoding", "identity"]), n: 300 } } },

  // Statuses.
  ...[201, 203, 400, 401, 403, 404, 405, 410, 429, 451, 456, 458, 500, 502, 503, 509].map((status): Case => ({ name: `status ${status}`, resource: SEG, pages: { [seg]: { status, headers: H(["Content-Type", "text/html"]), text: "<h1>no</h1>" } } })),
  { name: "status 204", resource: SEG, pages: { [seg]: { status: 204, headers: H(TS), frame: "close" } } },
  { name: "status 304", resource: SEG, pages: { [seg]: { status: 304, headers: H(["ETag", '"a"']), frame: "close" } } },
  { name: "404 after it played", resource: SEG, played: true, pages: { [seg]: { status: 404, headers: H(["Content-Type", "text/html"]), text: "gone" } } },

  // Redirects.
  { name: "302 to another host", resource: F, headers: range("bytes=0-9"), referer: "http://page.invalid/", pages: { [f]: away("http://cdn2.invalid/x/7.mp4?token=1"), "cdn2.invalid/x/7.mp4?token=1": { headers: H(MP4), n: 500 } } },
  { name: "301 to a path", resource: F, pages: { [f]: away("/other/7.mp4", 301), "cdn.invalid/other/7.mp4": { headers: H(MP4), n: 500 } } },
  { name: "307 beside it", resource: F, pages: { [f]: away("8.mp4", 307), "cdn.invalid/movie/user/pass/8.mp4": { headers: H(MP4), n: 500 } } },
  { name: "303, then 308", resource: F, pages: { [f]: away("//cdn2.invalid/a", 303), "cdn2.invalid/a": away("?b=1", 308), "cdn2.invalid/a?b=1": { headers: H(MP4), n: 500 } } },
  { name: "302 to a dead link", resource: F, pages: { [f]: away("http://cdn2.invalid/gone"), "cdn2.invalid/gone": { status: 404, text: "gone" } } },
  { name: "302 without a place", resource: F, pages: film({ status: 302, headers: H(["Content-Type", "text/html"]), text: "where?" }) },
  { name: "302 to an account", resource: F, pages: { [f]: away("http://u:p@cdn2.invalid/a"), "cdn2.invalid/a": { headers: H(MP4), n: 500 } } },
  { name: "302 to another scheme", resource: F, pages: film(away("rtmp://cdn2.invalid/a")) },
  { name: "302 to no address", resource: F, pages: film(away("http://")) },
  { name: "round and round", resource: F, pages: film(away("/movie/user/pass/7.mp4")) },
  { name: "302 to the home network", resource: F, pages: { [f]: away("http://lan.invalid/a.ts"), "lan.invalid/a.ts": { headers: H(TS), n: 500 } } },
  { name: "302 to this machine", resource: F, pages: film(away("http://self.invalid/a.ts")) },
  { name: "302 to this machine by address", resource: F, pages: film(away("http://127.0.0.1:3000/a.ts")) },
  { name: "302 to a link-local address", resource: F, pages: film(away("http://169.254.169.254/latest")) },

  // Not reached.
  { name: "nobody there", resource: "http://dead.invalid/a.ts" },
  { name: "unknown name", resource: "http://missing.invalid/a.ts" },
  { name: "this machine", resource: "http://127.0.0.1:3000/a.ts" },
  { name: "not http", resource: "ffrt http://cdn.invalid/a.ts", left: true },
  { name: "an account in the address", resource: "http://u:p@cdn.invalid/a.ts", pages: { "cdn.invalid/a.ts": { headers: H(TS), n: 100 } }, left: true },

  // How an address is written.
  { name: "odd characters", resource: "http://CDN.invalid:80/a b/ü|^{x}'\"<>`.ts?q=a b&r=ü|'\"<>^`{}#frag", pages: { "cdn.invalid/a%20b/%C3%BC|%5E%7Bx%7D'%22%3C%3E%60.ts?q=a%20b&r=%C3%BC|%27%22%3C%3E^`{}": { headers: H(TS), n: 100 } } },
  { name: "an empty query", resource: "http://cdn.invalid/a.ts?", pages: { "cdn.invalid/a.ts": { headers: H(TS), n: 100 } } },
  { name: "dots and a port", resource: "http://cdn.invalid:8080/a/../b/./c.ts?x=../y", pages: { "cdn.invalid:8080/b/c.ts?x=../y": { headers: H(TS), n: 100 } } },

  // Parts beside the stream.
  { name: "a key", resource: "http://cdn.invalid/k.bin", meta: { part: "key" }, pages: { "cdn.invalid/k.bin": { headers: H(["Content-Type", "text/plain"], ["ETag", '"k"'], ["Last-Modified", "Tue, 22 Dec 2026 10:00:00 GMT"]), n: 16 } } },
  { name: "a key, asked again", resource: "http://cdn.invalid/k.bin", headers: { "if-none-match": '"k"', "if-modified-since": "Tue, 22 Dec 2026 10:00:00 GMT" }, meta: { part: "key" }, pages: { "cdn.invalid/k.bin": { headers: H(["ETag", '"k"'], ["Last-Modified", "Tue, 22 Dec 2026 10:00:00 GMT"]), n: 16 } } },
  { name: "a key, refused", resource: "http://cdn.invalid/k.bin", meta: { part: "key" }, pages: { "cdn.invalid/k.bin": { status: 403, headers: H(["Content-Type", "text/html"]), text: "no" } } },
  { name: "an init segment", resource: "http://cdn.invalid/init.mp4", meta: { part: "file" }, pages: { "cdn.invalid/init.mp4": { headers: H(MP4, ["ETag", '"i"']), n: 800 } } },

  // Tokens.
  { name: "a foreign token", resource: SEG, how: "foreign" },
  { name: "an ended token", resource: SEG, how: "ended" },
  { name: "an unknown token", resource: SEG, how: "unknown", left: true },
  { name: "no token", resource: SEG, how: "none", left: true },
  { name: "two tokens", resource: SEG, how: "twice", left: true },
  { name: "a foreign token, HEAD", method: "HEAD", resource: SEG, how: "foreign" },

  // The app leaves.
  { name: "the app leaves", resource: F, leaves: 1000, pages: film({ headers: H(MP4), n: 4_000_000 }) },

  // /api/proxy with a name that is a file's.
  ...["mp4", "MKV", "ts", "m4a", "m2ts"].map((ext): Case => ({ name: `/api/proxy, .${ext}`, path: "/api/proxy", resource: `http://cdn.invalid/v/1.${ext}?x=.m3u8`, headers: range("bytes=0-9"), pages: { [`cdn.invalid/v/1.${ext}?x=.m3u8`]: { headers: H(MP4), n: 500 } } })),
  { name: "/api/proxy, a file, nobody there", path: "/api/proxy", resource: "http://dead.invalid/v/1.mp4" },
  { name: "/api/proxy, a file, 404", path: "/api/proxy", resource: "http://cdn.invalid/v/1.mp4", pages: { "cdn.invalid/v/1.mp4": { status: 404, text: "gone" } } },
  { name: "/api/proxy, a foreign token", path: "/api/proxy", resource: F, how: "foreign" },
  { name: "/api/proxy, a portal command", path: "/api/proxy", resource: "ffrt http://cdn.invalid/a.ts", left: true },
];

const M = "http://cdn.invalid/hls/7/index.m3u8";
const m = "cdn.invalid/hls/7/index.m3u8";
const list = (text: string, more: Page = {}): Page => ({ headers: H(HLS), text, ...more });
const VOD = "#EXTM3U\n#EXT-X-VERSION:3\n#EXT-X-TARGETDURATION:10\n#EXTINF:10,\nseg-1.ts\n#EXTINF:10,\n/abs/seg-2.ts?a=1&b=2\n#EXTINF:5,\nhttp://cdn2.invalid/seg-3.ts\n#EXT-X-ENDLIST\n";
const MASTER = `#EXTM3U
#EXT-X-MEDIA:TYPE=AUDIO,GROUP-ID="a",NAME="English",URI="audio/en.m3u8"
#EXT-X-MEDIA:TYPE=SUBTITLES,GROUP-ID="s",NAME="English",URI="subs/en"
#EXT-X-I-FRAME-STREAM-INF:BANDWIDTH=1,URI="iframes"
#EXT-X-SESSION-KEY:METHOD=AES-128,URI="k1"
#EXT-X-SESSION-DATA:DATA-ID="x",URI="data.json"
#EXT-X-STREAM-INF:BANDWIDTH=1000,AUDIO="a"
low.m3u8?t=1
#EXT-X-STREAM-INF:BANDWIDTH=2000
HIGH.M3U8
#EXT-X-STREAM-INF:BANDWIDTH=3000
variant/3
`;
const KEYS = `#EXTM3U
#EXT-X-KEY:METHOD=AES-128,URI="https://keys.invalid/k?id=1",IV=0x1
#EXT-X-MAP:URI="init.mp4",BYTERANGE="100@0"
#EXT-X-PART:DURATION=1,URI="p1.mp4"
#EXT-X-PRELOAD-HINT:TYPE=PART,URI="p2.mp4"
#EXT-X-RENDITION-REPORT:URI="../1/live",LAST-MSN=5
#EXT-X-KEY:METHOD=SAMPLE-AES,URI="skd://x",KEYFORMAT="com.apple.streamingkeydelivery"
#EXT-X-KEY:METHOD=SAMPLE-AES,URI="data:text/plain;base64,AAAA"
#EXT-X-KEY:METHOD=NONE,URI=""
#EXT-X-DATERANGE:ID="a",X-ASSET-URI="http://ads.invalid/a.m3u8",X-B="URI=c"
#EXTINF:2,
seg.m4s
`;
const watch: Case = { name: "", resource: M };
const playlists: Case[] = [
  { name: "a film's playlist", resource: M, pages: { [m]: list(VOD, { head: { headers: H(HLS) } }) } },
  { name: "with a referer", resource: M, referer: "http://page.invalid/", pages: { [m]: list(VOD) } },
  { name: "a master", resource: M, pages: { [m]: list(MASTER) } },
  { name: "keys and parts", resource: M, pages: { [m]: list(KEYS) } },
  { name: "a live channel's second playlist", resource: M, meta: { part: "playlist", brief: true, kind: "live", label: "One", itemType: "live", itemId: "9" }, pages: { [m]: list(KEYS) } },
  { name: "a live channel's second playlist, twice the same line", resource: M, meta: { part: "playlist", brief: true, kind: "live" }, pages: { [m]: list("#EXTM3U\na.ts\na.ts\nb.ts\n") } },
  { name: "carriage returns", resource: M, pages: { [m]: list(VOD.replace(/\n/g, "\r\n")) } },
  { name: "carriage returns alone", resource: M, pages: { [m]: list("#EXTM3U\r#EXTINF:1,\ra.ts\r") } },
  { name: "odd white space", resource: M, pages: { [m]: list("#EXTM3U\n\n  a.ts  \n \t \n b.ts c.ts\n #x\n#EXTINF:1, URI=\"d.ts\"\n　\nlast.ts") } },
  { name: "a byte order mark", resource: M, pages: { [m]: list("﻿#EXTM3U\na.ts\n") } },
  { name: "not UTF-8", resource: M, pages: { [m]: { headers: H(HLS), b64: Buffer.concat([Buffer.from("#EXTM3U\n#EXTINF:1,"), Buffer.from([0xe9, 0x20, 0xff]), Buffer.from("\na.ts\n")]).toString("base64") } } },
  { name: "names not ASCII", resource: M, pages: { [m]: list("#EXTM3U\nfilm é 1.ts\n%E9.ts\na|b^c.ts\n") } },
  { name: "lines of other schemes", resource: M, pages: { [m]: list("#EXTM3U\nrtmp://cdn.invalid/a\ndata:,x\n//cdn2.invalid/a.ts\n?x=1\n") } },
  { name: "a line that is no address", resource: M, pages: { [m]: list("#EXTM3U\nhttp://\n") }, left: true },
  { name: "longer than hapi's 1 KB, gzip accepted", resource: M, headers: { ...GZ, origin: "https://app.example.org" }, pages: { [m]: list(VOD + "#EXTINF:1,\nx.ts\n".repeat(100)) } },
  { name: "a range", resource: M, headers: range("bytes=0-6"), pages: { [m]: list(VOD) } },
  { name: "HEAD", method: "HEAD", resource: M, pages: { [m]: list(VOD) } },
  { name: "after a redirect", resource: M, pages: { [m]: away("http://cdn2.invalid/deep/er/x.m3u8?s=1"), "cdn2.invalid/deep/er/x.m3u8?s=1": list(VOD) } },
  { name: "packed with gzip", resource: M, pages: { [m]: { headers: H(HLS, ["Content-Encoding", "gzip"]), b64: zlib.gzipSync(VOD).toString("base64") } } },
  { name: "packed with deflate", resource: M, pages: { [m]: { headers: H(HLS, ["Content-Encoding", "deflate"]), b64: zlib.deflateSync(VOD).toString("base64") } } },
  { name: "packed with br", resource: M, pages: { [m]: { headers: H(HLS, ["Content-Encoding", "br"]), b64: zlib.brotliCompressSync(VOD).toString("base64") } }, left: true },
  { name: "an error page packed with br", resource: M, pages: { [m]: { status: 403, headers: H(["Content-Type", "text/html"], ["Content-Encoding", "br"]), b64: zlib.brotliCompressSync("<h1>no</h1>").toString("base64") } } },
  { name: "in chunks", resource: M, pages: { [m]: list(VOD, { frame: "chunked" }) } },
  { name: "HEAD says video", resource: "http://cdn.invalid/play/7", pages: { "cdn.invalid/play/7": { headers: H(["Content-Type", "video/mp4"]), n: 3000 } } },
  { name: "HEAD says video, a range", resource: "http://cdn.invalid/play/7", headers: range("bytes=0-99"), pages: { "cdn.invalid/play/7": { headers: H(MP4), n: 3000, when: { "bytes=0-99": part(0, 99, 3000) } } } },
  { name: "HEAD says octet-stream", resource: "http://cdn.invalid/play/7", headers: MEDIA, pages: { "cdn.invalid/play/7": { headers: H(["Content-Type", "application/octet-stream"]), n: 3000 } } },
  { name: "HEAD says video with a 404", resource: "http://cdn.invalid/play/7", pages: { "cdn.invalid/play/7": { headers: H(MP4), n: 3000, head: { status: 404, headers: H(MP4) } } } },
  { name: "HEAD is refused", resource: M, pages: { [m]: list(VOD, { head: { status: 405, headers: H(["Content-Type", "text/html"]) } }) } },
  { name: "HEAD fails", resource: M, pages: { [m]: list(VOD, { head: { frame: "none" } }) } },
  { name: "HEAD: too many requests", resource: M, pages: { [m]: list(VOD, { head: { status: 429 } }) } },
  { name: "no playlist", resource: M, pages: { [m]: { headers: H(["Content-Type", "text/html"]), text: "<html>expired</html>" } } },
  { name: "no playlist, long, gzip accepted", resource: M, headers: GZ, pages: { [m]: { headers: H(["Content-Type", "text/html"]), text: "x".repeat(2000) } } },
  { name: "no playlist, long, a range", resource: M, headers: range("bytes=0-9"), pages: { [m]: { headers: H(["Content-Type", "text/html"]), text: "x".repeat(2000) } } },
  { name: "nothing in it", resource: M, pages: { [m]: list("") } },
  ...[401, 403, 404, 500, 503].map((status): Case => ({ ...watch, name: `status ${status}`, pages: { [m]: { status, headers: H(["Content-Type", "text/html"]), text: "no" } } })),
  { name: "status 429", resource: M, pages: { [m]: { status: 429, text: "slow down" } } },
  { name: "cut", resource: M, pages: { [m]: list(VOD, { frame: "cut" }) } },
  { name: "closed without an answer", resource: M, pages: { [m]: { frame: "none" } } },
  { name: "nobody there", resource: "http://dead.invalid/a.m3u8" },
  { name: "this machine", resource: "http://127.0.0.1:3000/a.m3u8" },
  { name: "a foreign token", resource: M, how: "foreign" },
];

const xtream = { providerType: "xtream", hostname: "tv.invalid", port: 80, https: false, m3uUrl: "", xmltvUrl: "" };
const stalker = { providerType: "stalker", hostname: "portal.invalid", port: 8080, https: false, m3uUrl: "", xmltvUrl: "" };
// A host of its own: Node checks an address when it connects, and keeps connections.
const home = (name: string): Case => ({ name, resource: "http://lan2.invalid/a.ts", pages: { "lan2.invalid/a.ts": { headers: H(TS), n: 200 } } });
const scenarios: Scenario[] = [
  { name: "bytes", provider: xtream, cases: streams },
  { name: "playlists", provider: xtream, cases: playlists.map((c) => ({ path: "/api/proxy", ...c })) },
  { name: "home network off", provider: xtream, home: false, cases: [home("a machine at home"), { name: "redirected home", resource: SEG, pages: { [seg]: away("http://192.168.1.9/a.ts") } }] },
  {
    name: "a portal at home", provider: stalker, home: false, cases: [
      { name: "a segment", resource: SEG, pages: { [seg]: { headers: H(TS), n: 300 } } },
      { name: "a playlist", path: "/api/proxy", resource: M, pages: { [m]: list(VOD) } },
      { name: "the portal itself", resource: "http://portal.invalid:8080/a.ts", pages: { "portal.invalid:8080/a.ts": { headers: H(TS), n: 300 } } },
      home("another machine at home"),
    ],
  },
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

  const { initDB } = await import("../../../src/db");
  await initDB();
  const Hapi = await import("@hapi/hapi");
  const { serverConfig, initialConfig } = await import("../../../src/config/server");
  const { registerSecurityHeaders } = await import("../../../src/infra/webApp");
  const { registerHttpCaching } = await import("../../../src/infra/httpCaching");
  const { upstreamFacts } = await import("../../../src/infra/upstreamGuard");
  const { clientIp } = await import("../../../src/infra/clientIp");
  const { proxy } = await import("../../../src/routes/streaming/proxy");
  const tokens = await import("../../../src/services/StreamTokens");
  const { streamTracker } = await import("../../../src/services/StreamTracker");
  const { StreamFailure } = await import("../../../src/models/StreamFailure");
  const { SecurityEvent } = await import("../../../src/models/SecurityEvent");
  const { setLogBroadcaster } = await import("../../../src/infra/logger");

  const server = Hapi.server({ routes: serverConfig.routes, host: "127.0.0.1", port: 0 });
  server.route(proxy);
  registerHttpCaching(server);
  registerSecurityHeaders(server);
  let log: string[] = [];
  setLogBroadcaster((_level, message) => { if (/^\[(\/proxy|SmartProxy)/.test(message)) log.push(message); });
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

  let n = 0;
  const out: string[] = [];
  let total = 0, left = 0;
  for (const sc of scenarios) {
    Object.assign(initialConfig, sc.provider);
    if (sc.home === undefined) delete process.env.HOME_NETWORK_STREAMS; else process.env.HOME_NETWORK_STREAMS = String(sc.home);
    const cases: string[] = [];
    for (const c of sc.cases) {
      n++;
      const { left: isLeft, ...step } = c;
      const own = { kind: "movie", label: `Film ${n}`, category: "Films", itemType: "movie", itemId: String(n), profileId: 3, ...c.meta } as any;
      const token = tokens.mintStreamToken(c.resource, "viewer@example.org", c.referer, own);
      const held = tokens.heldToken(token)!;
      const id = own.itemId;
      if (c.played) {
        pages = { [seg]: { headers: H(TS), n: 10 } };
        await ask("GET", `/api/proxy/stream?t=${token}`, {});
      }
      if (c.how === "foreign") held.firstIp = "203.0.113.77";
      if (c.how === "ended") held.lastSeen = 0;
      const t = c.how === "unknown" ? "f".repeat(32) : token;
      const route = c.path ?? "/api/proxy/stream";
      const url = c.how === "none" ? route : `${route}?t=${t}${c.how === "twice" ? `&t=${t}` : ""}${c.more ?? ""}`;
      await sleep(5);
      await StreamFailure.destroy({ where: {} });
      await StreamFailure.create({ profileId: 3, itemType: own.itemType, itemId: id, failureCount: 1, attemptTokens: ["earlier"] } as any);
      const run = async (headers: Record<string, string>) => {
        pages = c.pages ?? {};
        asked = []; log = []; waits.length = 0;
        (streamTracker as any).sessions.clear();
        const events = Number(await SecurityEvent.count());
        const answer = await ask(c.method ?? "GET", url, headers, c.leaves);
        await sleep(c.leaves ? 150 : /cut|closed/.test(c.name) ? 60 : 15);
        if (["foreign", "unknown", "twice"].includes(c.how ?? "")) for (let i = 0; i < 60 && Number(await SecurityEvent.count()) === events; i++) await sleep(100);
        const fresh = (await SecurityEvent.findAll({ offset: events, limit: 10, order: [["id", "ASC"]], raw: true })) as any[];
        const row: any = await StreamFailure.findOne({ where: { itemType: own.itemType, itemId: id }, raw: true });
        const links: unknown[] = [];
        const named = new Map<string, string>();
        const text = answer.headers["content-type"]?.startsWith("application/vnd.apple.mpegurl") && !answer.headers["content-range"]
          ? answer.body.toString("utf8").replace(/\?t=([0-9a-f]{32})/g, (_, link: string) => {
            if (!named.has(link)) {
              named.set(link, String(named.size));
              const { createdAt, lastSeen, attemptId, profileId, ...entry } = tokens.heldToken(link)!;
              links.push({ ...entry, attempt: attemptId === token ? "the playlist's" : attemptId });
            }
            return `?t=LINK${named.get(link)}`;
          }) : undefined;
        const enc = answer.headers["content-encoding"];
        const body = enc === "gzip" ? zlib.gunzipSync(answer.body) : answer.body;
        const kept: Record<string, string> = { ...answer.headers };
        const given = Object.values(c.pages ?? {}).some((p) => p.headers?.some(([k]) => k === "Date"));
        if (!given) delete kept.date;
        return {
          answer: {
            status: answer.status, headers: kept, stamped: answer.stamp.length > 0,
            ...(c.leaves ? {} : { length: body.length, sha1: sha1(body), whole: answer.whole }),
            ...(text !== undefined ? { text } : body.length < 300 && /json/.test(kept["content-type"] ?? "") ? { text: body.toString("utf8") } : {}),
          },
          ...(links.length ? { links } : {}),
          asked, ...(waits.length ? { waits: waits.length } : {}),
          touches: streamTracker.list().map((s) => ({ type: s.type, ip: s.ip, resource: s.resource, user: s.user, kind: s.kind, label: s.label, category: s.category })),
          counted: row.failureCount === 0 ? { ok: true } : row.failureCount > 1 ? { ok: false, status: row.lastStatus, error: String(row.lastError).replace(/127\.0\.0\.1:\d+/, "ADDRESS"), host: row.upstreamHost } : null,
          ...(fresh.length ? { events: fresh.map((e) => ({ kind: e.kind, path: e.path, detail: e.detail })) } : {}),
          log: log.map((l) => l.replace(/ECONNREFUSED .*?(?=\)|$)/, "ECONNREFUSED")),
          ...(c.leaves ? { closed: ![...open].some((s) => s.bytesWritten > 100_000) } : {}),
        };
      };
      let nodeCompressed: unknown;
      if (c.identity) {
        const first = await run(c.headers ?? {});
        nodeCompressed = { status: first.answer.status, headers: first.answer.headers };
        await StreamFailure.update({ failureCount: 1 } as any, { where: {} });
        const { "accept-encoding": _, ...plain } = c.headers ?? {};
        // The same attempt has played by now: what is counted is the first run's.
        const second = await run(plain);
        cases.push(JSON.stringify({ ...step, meta: own, ...second, counted: first.counted, nodeCompressed }));
      } else if (isLeft) {
        const { answer } = await run(c.headers ?? {});
        cases.push(JSON.stringify({ ...step, meta: own, left: true, answer: { status: answer.status } }));
        left++;
      } else {
        cases.push(JSON.stringify({ ...step, meta: own, ...(await run(c.headers ?? {})) }));
      }
      total++;
    }
    out.push(`{"head":${JSON.stringify({ name: sc.name, facts: upstreamFacts(), direct: sc.provider.providerType !== "stalker", home: sc.home ?? true })},"cases":[\n${cases.join(",\n")}]}`);
  }
  const file = path.join(here, "stream-relay.json");
  fs.writeFileSync(file, `{"names":${JSON.stringify(NAMES)},"dead":${JSON.stringify(DEAD)},"namesAsSent":${JSON.stringify(rawNames)},\n"scenarios":[\n${out.join(",\n")}]}\n`);
  console.log(`stream-relay.json: ${total} requests, ${left} left to Node, ${fs.statSync(file).size} bytes`);
}

main().then(() => process.exit(0), (e) => { console.error(e); process.exit(1); });
