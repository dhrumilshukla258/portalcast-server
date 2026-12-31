// Writes rust/tests/cases/images.json: the image routes (GET /api/images/tmdb/{size}/{file},
// /api/images/proxy and /api/images/{slug*}) as Node answers them through hapi, with its security
// headers and GET caching (the same wrappers as gen-guide.ts), for rust/crates/media/src/image_relay.rs.
//
// The network is a stand-in: names come from NAMES, and every connection Node makes, whatever
// address it checked, ends at one small HTTP server on this machine (this generator's own detour: the
// relays themselves never reach loopback). That server answers from `pages`, by Host and path; an
// address in DEAD refuses the connection. TMDB is asked over HTTPS, so axios gets an adapter that
// reads the same pages. A page's body is `b64` and then `zeros` zero bytes.
//
// Also recorded: privateAddress.ts for every spelling its tests use and more (`addresses`), and
// upstreamGuard.ts allowedAddresses for several providers (`hosts`), both for rust/crates/net/src/upstream.rs
// and private_address.rs. `left: true` marks a request Rust leaves to Node. A right signature is
// recorded as `SIGNED` (the secret is new in every run).
// Run: node scripts/in-temp.mjs rust/tests/cases/gen-images.ts
import crypto from "crypto";
import dns from "dns";
import { createRequire } from "module";
import fs from "fs";
import http from "http";
import net from "net";
import os from "os";
import path from "path";
import zlib from "zlib";

process.env.SQLITE_DB_PATH = fs.mkdtempSync(path.join(os.tmpdir(), "pc-gen-images-"));
process.env.JWT_SECRET = crypto.randomBytes(24).toString("hex"); // the signatures are recorded as SIGNED
delete process.env.HOME_NETWORK_STREAMS;
const here = path.dirname(new URL(import.meta.url).pathname.replace(/^\/([A-Za-z]:)/, "$1"));

const NAMES: Record<string, string[]> = {
  "portal.invalid": ["192.168.1.5"],
  // Node's side asks TMDB through axios (a stand-in here); Rust looks the name up.
  "image.tmdb.org": ["203.0.113.20"],
  "tv.invalid": ["203.0.113.5"],
  "lists.invalid": ["203.0.113.6"],
  "cdn.invalid": ["203.0.113.10"],
  "cdn6.invalid": ["2001:4860::10"],
  "both.invalid": ["10.0.0.2", "203.0.113.11"],
  "lan.invalid": ["192.168.1.9"],
  "self.invalid": ["127.0.0.1"],
  "mapped.invalid": ["::ffff:192.168.1.9"],
  "dead.invalid": ["203.0.113.99"],
  "nas.invalid": ["192.168.1.7"],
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

interface Page { status?: number; headers?: Record<string, string>; b64?: string; zeros?: number; cut?: boolean; chunked?: boolean }
const pages: Record<string, Page> = {};
const bodyOf = (p: Page) => Buffer.concat([Buffer.from(p.b64 ?? "", "base64"), Buffer.alloc(p.zeros ?? 0)]);

const HEAD: Record<string, Buffer> = {
  png: Buffer.from([0x89, 0x50, 0x4e, 0x47, 0x0d, 0x0a, 0x1a, 0x0a]),
  jpg: Buffer.from([0xff, 0xd8, 0xff, 0xe0]),
  gif: Buffer.from("GIF89a"),
  webp: Buffer.from("RIFF\x10\0\0\0WEBPVP8 ", "latin1"),
  bmp: Buffer.from("BM"),
  ico: Buffer.from([0, 0, 1, 0, 1, 0]),
  avif: Buffer.from("\0\0\0\x20ftypavif", "latin1"),
};
/** An image of that kind, `mark` making its bytes its own. */
const image = (kind: string, mark: string, zeros = 40, more: Partial<Page> = {}): Page => ({
  headers: { "content-type": "application/octet-stream" },
  b64: Buffer.concat([HEAD[kind], Buffer.from(mark)]).toString("base64"), zeros, ...more,
});
const text = (s: string, more: Partial<Page> = {}): Page => ({ headers: { "content-type": "text/html" }, b64: Buffer.from(s).toString("base64"), ...more });
const away = (location: string, status = 302): Page => ({ status, headers: { location } });
const packed = (coding: string, s: string | Buffer, pack: (b: Buffer) => Buffer): Page => ({
  headers: { "content-type": "image/svg+xml", "content-encoding": coding }, b64: pack(Buffer.from(s as any)).toString("base64"),
});
const MB = 1024 * 1024;

interface Step { name: string; url: string; headers?: Record<string, string>; method?: string; left?: boolean }
interface Seed { file: string; b64: string; zeros?: number; ageDays: number }
interface Scenario { name: string; provider: Record<string, unknown>; gb: number; seeds?: Seed[]; steps: Step[] }

const sha1 = (b: Buffer | string) => crypto.createHash("sha1").update(b).digest("hex");
const relayFile = (address: string) => { const h = sha1(address); return `relay/${h.slice(0, 2)}/${h}`; };

async function main() {
  const { initDB } = await import("../../../src/db");
  await initDB();
  const Hapi = await import("@hapi/hapi");
  // The server's code gets axios's CommonJS build here, other importers the ES one: both are stubbed.
  const axiosBuilds = [(await import("axios")).default, createRequire(import.meta.url)("axios")];
  const { serverConfig, initialConfig } = await import("../../../src/config/server");
  const { saveSetting } = await import("../../../src/config/settings");
  const { registerSecurityHeaders } = await import("../../../src/infra/webApp");
  const { registerHttpCaching } = await import("../../../src/infra/httpCaching");
  const { playlistDomainRoutes } = await import("../../../src/routes/stalkerV2/playlist");
  const { localStreamRoutes } = await import("../../../src/routes/library/stream");
  const { imageProxySignature } = await import("../../../src/providers/portalAssets");
  const { isNotPublicAddress, isHomeAddress } = await import("../../../src/infra/privateAddress");
  const guard = await import("../../../src/infra/upstreamGuard");

  // What the front door is told about the provider (the stamp's `upstream`): never the playlist
  // link itself, which holds the account.
  const upstreamFacts = () => {
    const place = (url: URL | null) => url && { host: guard.hostKey(url.hostname), port: Number(url.port || (url.protocol === "https:" ? 443 : 80)) };
    let guide: URL | null = null;
    try { if (initialConfig.providerType === "m3u" && initialConfig.xmltvUrl) guide = new URL(initialConfig.xmltvUrl); } catch { /* none */ }
    return {
      base: `${initialConfig.https ? "https" : "http"}://${initialConfig.hostname}:${initialConfig.port}`,
      provider: place(guard.providerAddress()), guide: place(guide), direct: true,
    };
  };

  // ── the stand-in network ──
  let asked: string[] = [];
  let sent: http.IncomingHttpHeaders | null = null;
  const stub = http.createServer((req, res) => {
    const key = `${req.headers.host}${req.url}`;
    asked.push(`${req.method} ${key}`);
    sent ??= req.headers;
    const page = pages[key];
    if (!page) return void res.writeHead(404, { "content-type": "text/plain" }).end("no such page");
    const body = bodyOf(page);
    const headers: Record<string, string> = { ...page.headers };
    if (page.cut) {
      res.writeHead(200, { ...headers, "content-length": String(body.length + 100) });
      res.write(body, () => setTimeout(() => res.destroy(), 20));
      return;
    }
    if (!page.chunked && page.status !== 204 && headers["content-length"] === undefined) headers["content-length"] = String(body.length);
    res.writeHead(page.status ?? 200, headers);
    res.on("error", () => undefined);
    res.end(body);
  });
  await new Promise<void>((done) => stub.listen(0, "127.0.0.1", done));
  const port = (stub.address() as net.AddressInfo).port;
  const closed = net.createServer();
  await new Promise<void>((done) => closed.listen(0, "127.0.0.1", done));
  const closedPort = (closed.address() as net.AddressInfo).port;
  await new Promise<void>((done) => closed.close(() => done()));
  let connected: string[] = [];
  const connect = net.connect;
  (net as any).connect = (options: any, callback: any) => {
    let to = "", isKnown = false, isLate = false;
    const host = options.host ?? options.hostname;
    const late = (err: any, list: any, cb: any) => {
      if (err) return cb(err);
      connected.push(list[0].address);
      if (DEAD.includes(list[0].address)) return cb(Object.assign(new Error("connect ECONNREFUSED"), { code: "ECONNREFUSED" }));
      cb(null, [{ address: "127.0.0.1", family: 4 }]);
    };
    let waiting: ((err: any, list: any) => void) | undefined;
    (options.lookup ?? dns.lookup)(host, { all: true }, (err: any, list: any) => {
      isKnown = true;
      if (isLate) return waiting!(err, list);
      if (!err) to = list[0].address;
    });
    if (!isKnown) {
      // A guard that answers later (upstreamGuard.ts checkedLookup): the socket waits for it.
      isLate = true;
      return (connect as any)({ host: "later.invalid", port, lookup: (_h: string, _o: any, cb: any) => { waiting = (err, list) => late(err, list, cb); } }, callback);
    }
    if (!to) {
      // The name is unknown: the socket fails as a lookup would make it fail.
      return (connect as any)({ host: "missing.invalid", port: 80, lookup: (h: string, _o: any, cb: any) => cb(Object.assign(new Error(`getaddrinfo ENOTFOUND ${h}`), { code: "ENOTFOUND" })) }, callback);
    }
    connected.push(to);
    return (connect as any)({ host: "127.0.0.1", port: DEAD.includes(to) ? closedPort : port }, callback);
  };
  for (const build of axiosBuilds) build.defaults.adapter = async (config: any) => {
    const url = new URL(config.url);
    const key = `${url.host}${url.pathname}${url.search}`;
    asked.push(`GET ${key}`);
    const page = pages[key];
    const status = page ? page.status ?? 200 : 404;
    if (page?.cut) throw new Error("socket hang up");
    const response = { data: page ? bodyOf(page) : Buffer.from("no such page"), status, statusText: "", headers: page?.headers ?? {}, config, request: {} };
    if (status < 200 || status >= 300) throw Object.assign(new Error(`Request failed with status code ${status}`), { response, config });
    return response as any;
  };

  const server = Hapi.server({ routes: serverConfig.routes });
  server.route(playlistDomainRoutes);
  server.route(localStreamRoutes);
  registerSecurityHeaders(server);
  registerHttpCaching(server);
  const events: string[] = [];
  const { SecurityEvent } = await import("../../../src/models/SecurityEvent");
  const before = async () => Number(await SecurityEvent.count());

  const P = "http://portal.invalid:8080";
  const proxied = (address: string) => { const u = Buffer.from(address, "utf8").toString("base64url"); return `/api/images/proxy?u=${u}&s=${imageProxySignature(u)}`; };
  const S = (name: string, url: string, headers: Record<string, string> = {}, more: Partial<Step> = {}): Step => ({ name, url, headers, ...more });
  const GZ = { "accept-encoding": "gzip, deflate, br" };
  const SVG = `<svg xmlns="http://www.w3.org/2000/svg"><path d="M0 0"/></svg>`;
  const BIGSVG = `<svg xmlns="http://www.w3.org/2000/svg">${`<path d="M0 0L10 10"/>`.repeat(120)}</svg>`;

  // ── pages ──
  const at = (host: string, entries: Record<string, Page>) => { for (const [p, page] of Object.entries(entries)) pages[`${host}${p}`] = page; };
  at("portal.invalid:8080", {
    "/logos/one.png": image("png", "one"), "/logos/a.jpg": image("jpg", "a"), "/logos/a.gif": image("gif", "a"),
    "/logos/a.webp": image("webp", "a"), "/logos/a.bmp": image("bmp", "a"), "/logos/big.bmp": image("bmp", "big", 3000),
    "/logos/a.ico": image("ico", "a"), "/logos/big.ico": image("ico", "big", 2000), "/logos/a.avif.png": image("avif", "a"),
    "/logos/small.svg": text(SVG), "/logos/big.svg": text(BIGSVG),
    "/logos/xml.svg": text(`﻿ \n<?xml version="1.0"?>\n<!-- a > b -->\n<!-- c --><!DOCTYPE svg PUBLIC "x">\n<SVG\nwidth="1">`),
    "/logos/late.svg": text(`<!-- ${"x".repeat(600)} --><svg>`), "/logos/word.svg": text("<svgx></svgx>"),
    "/logos/long.svg": text("<ſvg ></ſvg>"),
    "/logos/tiny.png": { b64: HEAD.png.toString("base64") },
    "/logos/named.png": image("jpg", "really a jpeg"), "/logos/UPPER.PNG": image("png", "upper"),
    "/logos/range.png": image("png", "0123456789", 90),
    "/logos/with%20space.png": image("png", "space"), "/logos/plus+sign.png": image("png", "plus"),
    "/logos/%E6%97%A5%E6%9C%AC.png": image("png", "nihon"), "/logos/%2541.png": image("png", "percent"), "/logos/%41.png": image("png", "escaped a"),
    "/logos//double.png": image("png", "double"), "/tmdb/only.png": image("png", "only"), "/proxy/x.png": image("png", "x"), "/local/x.png": image("png", "lx"),
    "/tmdb/w500/a/b.png": image("png", "deeper"),
    "/logos/here.png": away("/logos/one.png"), "/logos/rel.png": away("one.png"), "/logos/other-port.png": away("http://portal.invalid:9090/x.png"),
    "/logos/cdn.png": away("http://cdn.invalid/p.png", 301), "/logos/lan.png": away("http://lan.invalid/x.png"),
    "/logos/self.png": away("http://127.0.0.1:3000/x.png"), "/logos/mapped.png": away("http://mapped.invalid/x.png"),
    "/logos/file.png": away("file:///etc/x.png"), "/logos/nowhere.png": away("http://missing.invalid/x.png"),
    "/logos/bad-location.png": away("http://"), "/logos/empty-location.png": { status: 302, headers: { location: "" } },
    "/logos/no-location.png": { status: 302 }, "/logos/unmodified.png": { status: 304 },
    "/logos/r3.png": away("/logos/r2.png", 303), "/logos/r2.png": away("/logos/r1.png", 307), "/logos/r1.png": away("/logos/one.png", 308),
    "/logos/r4.png": away("/logos/r3.png"), "/logos/loop.png": away("/logos/loop.png"),
    "/logos/500.png": text("oops", { status: 500 }), "/logos/204.png": { status: 204 }, "/logos/html.png": text("<html>no</html>"),
    "/logos/empty.png": { b64: "" }, "/logos/201.png": image("png", "created", 40, { status: 201 }),
    "/logos/over.png": image("png", "over", 8 * MB, { chunked: true }), "/logos/declared.png": image("png", "declared", 8 * MB),
    "/logos/exact.png": image("png", "exact", 8 * MB - 13), "/logos/mid.png": image("png", "mid", 3 * MB),
    "/logos/cut.png": image("png", "cut", 500, { cut: true }), "/logos/chunked.png": image("png", "chunked", 5000, { chunked: true }),
    "/logos/gzip.svg": packed("gzip", BIGSVG, zlib.gzipSync), "/logos/xgzip.svg": packed("x-gzip", SVG, zlib.gzipSync),
    "/logos/deflate.svg": packed("deflate", BIGSVG, zlib.deflateSync), "/logos/raw.svg": packed("deflate", BIGSVG, zlib.deflateRawSync),
    "/logos/bad-gzip.svg": packed("gzip", "not gzip at all", (b) => b), "/logos/bomb.png": packed("gzip", Buffer.concat([HEAD.png, Buffer.alloc(9 * MB)]), zlib.gzipSync),
    "/logos/query.png": image("png", "query"), "/poster.php": image("png", "php"),
  });
  at("portal.invalid:9090", { "/x.png": image("png", "other port") });
  at("cdn.invalid", {
    "/p.png": image("png", "cdn"), "/a.jpg?w=1&h=2": image("jpg", "query"), "/noext": image("webp", "noext"), "/x/%7Bid%7D.png": image("png", "braces"),
    "/r6.png": away("/r5.png"), "/r5.png": away("/r4.png"), "/r4.png": away("/r3.png"), "/r3.png": away("/r2.png"), "/r2.png": away("/r1.png"), "/r1.png": away("/p.png"),
    "/to-portal.png": away("http://portal.invalid:8080/logos/one.png"), "/to-portal-page.png": away("http://portal.invalid:8080/poster.php"),
    "/to-lan.png": away("http://192.168.1.9/x.png"), "/to-user.png": away("http://user:pw@cdn.invalid/p.png"), "/to-mail.png": away("ftp://cdn.invalid/p.png"),
    "/html.png": text("<!doctype html>"), "/gone.png": text("gone", { status: 410 }), "/svg": text(BIGSVG), "/cut.png": image("png", "cut", 100, { cut: true }),
  });
  at("cdn.invalid:8443", { "/p.png": image("png", "8443") });
  at("[2001:4860::10]", { "/six.png": image("png", "six literal") });
  at("cdn6.invalid", { "/six.png": image("png", "six") });
  at("both.invalid", { "/b.png": image("png", "both") });
  at("lan.invalid", { "/x.png": image("png", "lan") });
  at("tv.invalid", { "/p.png": image("png", "tv"), "/logos/z.png": image("png", "z"), "/m.png": image("png", "m") });
  at("lists.invalid:8000", { "/logo.png": image("png", "lists"), "/get.php": image("png", "no") });
  at("nas.invalid:8080", { "/logo.png": image("png", "nas"), "/other": image("png", "nas other") });
  at("nas.invalid", { "/logo.png": image("png", "nas 80") });
  at("image.tmdb.org", {
    "/t/p/w500/poster1.jpg": image("jpg", "poster one", 2000), "/t/p/w1280/back1.jpg": image("jpg", "backdrop one", 2500),
    "/t/p/w500/logo1.png": image("png", "logo"), "/t/p/w500/logo2.svg": text(BIGSVG), "/t/p/w500/art1.webp": image("webp", "art"), "/t/p/w500/pic1.jpeg": image("jpg", "jpeg"),
    "/t/p/w500/empty1.jpg": { b64: "" }, "/t/p/w1280/huge1.png": image("png", "huge", 5 * MB), "/t/p/w500/html1.jpg": text("<html>"), "/t/p/w500/down1.jpg": image("jpg", "x", 0, { cut: true }),
    "/t/p/w500/nocache.jpg": image("jpg", "nocache"),
  });

  const portal = { providerType: "stalker", hostname: "portal.invalid", port: 8080, https: false, m3uUrl: "", xmltvUrl: "" };
  const range = (r: string, more: Record<string, string> = {}) => ({ range: r, ...more });
  const pathOf = (p: string) => `/api/images/logos/${p}`;
  const scenarios: Scenario[] = [
    {
      name: "portal images", provider: portal, gb: 200, steps: [
        S("png", pathOf("one.png")), S("again, from memory", pathOf("one.png")), S("origin", pathOf("one.png"), { origin: "https://app.example.org" }),
        S("jpg", pathOf("a.jpg")), S("gif", pathOf("a.gif")), S("webp", pathOf("a.webp")), S("bmp", pathOf("a.bmp")), S("bmp, gzip asked", pathOf("big.bmp"), GZ), S("bmp, plain", pathOf("big.bmp")),
        S("ico", pathOf("a.ico")), S("ico, gzip asked", pathOf("big.ico"), GZ), S("avif named png", pathOf("a.avif.png")),
        S("svg", pathOf("small.svg"), GZ), S("svg, gzip", pathOf("big.svg"), GZ), S("svg, deflate", pathOf("big.svg"), { "accept-encoding": "deflate" }), S("svg, plain", pathOf("big.svg")),
        S("svg, gzip and a range", pathOf("big.svg"), range("bytes=0-9", GZ)), S("svg, a range", pathOf("big.svg"), range("bytes=0-9")), S("svg, odd encodings", pathOf("big.svg"), { "accept-encoding": "br;q=1, identity;q=0.5" }),
        S("svg with prolog", pathOf("xml.svg")), S("svg after 512 bytes", pathOf("late.svg")), S("svgx", pathOf("word.svg")), S("long s", pathOf("long.svg")), S("8 bytes of png", pathOf("tiny.png")),
        S("named by its bytes", pathOf("named.png")), S("upper case name", pathOf("UPPER.PNG")),
        S("space", pathOf("with%20space.png")), S("plus", pathOf("plus+sign.png")), S("plus escaped", pathOf("plus%2Bsign.png")), S("not ASCII", pathOf("%E6%97%A5%E6%9C%AC.png")), S("not ASCII, lower hex", pathOf("%e6%97%a5%e6%9c%ac.png")),
        S("percent sign", pathOf("%2541.png")), S("escaped letter", pathOf("%41.png")), S("bad escape", pathOf("%zz.png"), {}, { left: true }), S("cut escape", pathOf("a%E6.png"), {}, { left: true }),
        S("double slash", pathOf("/double.png")), S("two under tmdb", "/api/images/tmdb/only.png"), S("three under tmdb", "/api/images/tmdb/w500/a/b.png"), S("under proxy", "/api/images/proxy/x.png"), S("under local", "/api/images/local/x.png"),
        S("query ignored", `${pathOf("query.png")}?v=2`), S("dots", pathOf("a..b.png")), S("question mark", pathOf("a%3Fb.png")), S("hash", pathOf("a%23b.png")), S("a slash escaped", "/api/images/logos%2Fone.png"),
        S("not an image name", "/api/images/server/load.php"), S("name with a query escaped", "/api/images/load.php%3Fx=.png"), S("no extension", pathOf("one")), S("newline after", pathOf("one.png%0A"), {}, { left: true }),
        S("nothing", "/api/images/", {}, { left: true }), S("HEAD", pathOf("one.png"), {}, { method: "HEAD", left: true }), S("If-None-Match", pathOf("one.png"), { "if-none-match": '"x", *' }), S("If-Modified-Since", pathOf("one.png"), { "if-modified-since": "Tue, 22 Dec 2026 10:00:00 GMT" }),
      ],
    },
    {
      name: "ranges", provider: portal, gb: 200, steps: [
        ...["bytes=0-9", "bytes=5-", "bytes=-5", "bytes=0-100000", "bytes=107-107", "BYTES=1-2", "bytes= ,1-2", "bytes=1-2,5-6", "bytes=1-2, 3-6", "bytes=0-", "bytes=1-2,", "bytes=3-3 , 4-9", "bytes=0-3,2-1"].map((r) => S(r, pathOf("range.png"), range(r))),
        ...["bytes=108-", "bytes=5-2", "bytes=-0", "bytes=a-b", "items=0-1", "bytes=", "bytes 0-1", "bytes=1-2;3-4"].map((r) => S(r, pathOf("range.png"), range(r, { origin: "https://app.example.org" }))),
        S("suffix longer than the image", pathOf("range.png"), range("bytes=-500"), { left: true }),
        S("If-Range", pathOf("range.png"), range("bytes=0-9", { "if-range": '"x"' })), S("a range of nothing found", pathOf("html.png"), range("bytes=0-9")),
        S("If-None-Match and a range", pathOf("range.png"), range("bytes=0-9", { "if-none-match": "*" })), S("a range, gzip asked", pathOf("range.png"), range("bytes=0-9", GZ)),
      ],
    },
    {
      name: "what the portal answers", provider: portal, gb: 200, steps: [
        ...["here", "rel", "other-port", "cdn", "lan", "self", "mapped", "file", "nowhere", "bad-location", "empty-location", "no-location", "unmodified", "r3", "r4", "loop", "500", "204", "empty", "201", "missing", "cut", "chunked", "over", "declared", "exact", "mid", "bomb"].map((n) => S(n, pathOf(`${n}.png`))),
        S("missing, remembered", pathOf("missing.png")), S("refused, remembered", pathOf("lan.png")), S("unreachable, asked again", pathOf("cut.png")), S("over 2 MB, from disk", pathOf("mid.png")), S("over 2 MB, a range", pathOf("mid.png"), range("bytes=1000000-1000999")),
        S("over 2 MB, its end", pathOf("exact.png"), range("bytes=-100")),
        ...["gzip", "xgzip", "deflate", "raw", "bad-gzip"].map((n) => S(n, pathOf(`${n}.svg`))),
      ],
    },
    {
      name: "the signed proxy", provider: portal, gb: 200, steps: [
        S("no u", "/api/images/proxy"), S("empty u", "/api/images/proxy?u=&s=x"), S("no signature", "/api/images/proxy?u=aHR0cDovL3g"), S("wrong signature", "/api/images/proxy?u=aHR0cDovL3g&s=bad", { "user-agent": "tester" }),
        S("signature of the right length", `/api/images/proxy?u=aHR0cDovL3g&s=${"A".repeat(22)}`), S("u twice", "/api/images/proxy?u=a&u=b&s=c", {}, { left: true }), S("s twice", `${proxied("http://cdn.invalid/p.png")}&s=x`, {}, { left: true }),
        S("not an address", proxied("nonsense"), {}, { left: true }), S("ftp", proxied("ftp://cdn.invalid/a.png")), S("javascript", proxied("javascript:alert(1)")),
        S("public", proxied("http://cdn.invalid/p.png")), S("public, again", proxied("http://cdn.invalid/p.png")), S("escaped key", proxied("http://cdn.invalid/p.png").replace("?u=", "?%75=")), S("more keys", `${proxied("http://cdn.invalid/p.png")}&w=300`),
        S("query", proxied("http://cdn.invalid/a.jpg?w=1&h=2")), S("no extension", proxied("http://cdn.invalid/noext")), S("braces", proxied("http://cdn.invalid/x/{id}.png")), S("fragment", proxied("http://cdn.invalid/p.png#top")),
        S("upper case host", proxied("HTTP://CDN.invalid/p.png")), S("dot after the host", proxied("http://cdn.invalid./p.png")), S("another port", proxied("http://cdn.invalid:8443/p.png")), S("a port never used", proxied("http://cdn.invalid:6000/p.png")),
        S("IPv6 name", proxied("http://cdn6.invalid/six.png")), S("IPv6 address", proxied("http://[2001:4860::10]/six.png")), S("public and private", proxied("http://both.invalid/b.png")),
        S("home", proxied("http://lan.invalid/x.png")), S("home, by address", proxied("http://192.168.1.9/x.png")), S("home, as a number", proxied("http://3232235785/x.png")), S("this machine", proxied("http://self.invalid/x.png")), S("this machine, IPv6", proxied("http://[::1]:3000/x.png")), S("written as IPv6", proxied("http://[::ffff:192.168.1.9]/x.png")), S("NAT64", proxied("http://[64:ff9b::c0a8:109]/x.png")), S("carrier range", proxied("http://100.64.0.1/x.png")), S("link-local", proxied("http://169.254.169.254/latest.png")),
        S("the provider's image", proxied(`${P}/logos/one.png`)), S("the provider's page", proxied(`${P}/poster.php`)), S("the provider's image with a query", proxied(`${P}/logos/one.png?x=1`)), S("the provider, another port", proxied("http://portal.invalid:9090/x.png")),
        S("five redirects", proxied("http://cdn.invalid/r5.png")), S("six redirects", proxied("http://cdn.invalid/r6.png")), S("to the provider's image", proxied("http://cdn.invalid/to-portal.png")), S("to the provider's page", proxied("http://cdn.invalid/to-portal-page.png")), S("to a home address", proxied("http://cdn.invalid/to-lan.png")), S("to an account", proxied("http://cdn.invalid/to-user.png")), S("to ftp", proxied("http://cdn.invalid/to-mail.png")),
        S("an account in it", proxied("http://user:pw@cdn.invalid/p.png")), S("an account, at home", proxied("http://user:pw@lan.invalid/p.png")), S("html", proxied("http://cdn.invalid/html.png")), S("410", proxied("http://cdn.invalid/gone.png")), S("svg", proxied("http://cdn.invalid/svg"), GZ), S("cut", proxied("http://cdn.invalid/cut.png")),
        S("unknown name", proxied("http://missing.invalid/p.png")), S("nobody there", proxied("http://dead.invalid/p.png")), S("nobody there, again", proxied("http://dead.invalid/p.png")),
      ],
    },
    {
      name: "TMDB", provider: portal, gb: 200, steps: [
        ...["w45", "w92", "w154", "w185", "w300", "w342", "w500", "h632"].map((s) => S(s, `/api/images/tmdb/${s}/poster1.jpg`)), ...["w780", "w1280", "original"].map((s) => S(s, `/api/images/tmdb/${s}/back1.jpg`)),
        S("size not known", "/api/images/tmdb/w501/poster1.jpg"), S("size upper case", "/api/images/tmdb/W500/poster1.jpg"), S("file too short", "/api/images/tmdb/w500/abc.jpg"), S("file type", "/api/images/tmdb/w500/poster1.gif"), S("file upper case type", "/api/images/tmdb/w500/poster1.JPG"), S("file with dots", "/api/images/tmdb/w500/a..b.jpg"),
        S("escaped", "/api/images/tmdb/w500/poster%31.jpg", {}, { left: true }), S("escaped slash", "/api/images/tmdb/w500/..%2Fposter1.jpg", {}, { left: true }),
        S("png", "/api/images/tmdb/w342/logo1.png"), S("svg", "/api/images/tmdb/w342/logo2.svg", GZ), S("svg, plain", "/api/images/tmdb/w342/logo2.svg"), S("webp", "/api/images/tmdb/w342/art1.webp"), S("jpeg", "/api/images/tmdb/w342/pic1.jpeg"), S("query", "/api/images/tmdb/w342/poster1.jpg?x=1"),
        S("a range", "/api/images/tmdb/w342/poster1.jpg", range("bytes=0-99")), S("a range too far", "/api/images/tmdb/w342/poster1.jpg", range("bytes=99999-")),
        S("missing", "/api/images/tmdb/w185/missing1.jpg"), S("missing, original", "/api/images/tmdb/original/missing1.jpg", { origin: "https://app.example.org" }), S("missing, a range", "/api/images/tmdb/w185/missing1.jpg", range("bytes=0-9")),
        S("failed", "/api/images/tmdb/w185/down1.jpg"), S("nothing in it", "/api/images/tmdb/w185/empty1.jpg"), S("5 MB", "/api/images/tmdb/original/huge1.png"), S("5 MB, a range", "/api/images/tmdb/original/huge1.png", range("bytes=5000000-5000009")), S("html as Node keeps it", "/api/images/tmdb/w185/html1.jpg"),
      ],
    },
    {
      name: "from the folder", provider: { ...portal, hostname: "tv.invalid", port: 80, providerType: "xtream" }, gb: 200,
      seeds: [
        { file: "w500/seeded1.jpg", b64: HEAD.jpg.toString("base64"), zeros: 100, ageDays: 40 }, { file: "w500/seeded2.jpg", b64: HEAD.jpg.toString("base64"), zeros: 120, ageDays: 0.5 },
        { file: "w1280/seeded3.jpg", b64: HEAD.jpg.toString("base64"), zeros: 3 * MB, ageDays: 3 }, { file: "w342/seeded4.jpg", b64: HEAD.jpg.toString("base64"), zeros: 10, ageDays: 3 },
        { file: relayFile("http://tv.invalid:80/m.png"), b64: HEAD.gif.toString("base64"), zeros: 60, ageDays: 9 }, { file: relayFile("http://cdn.invalid/seed.png"), b64: Buffer.from("<html>").toString("base64"), ageDays: 9 },
      ],
      steps: [
        S("kept", "/api/images/tmdb/w185/seeded1.jpg"), S("kept, not old", "/api/images/tmdb/w185/seeded2.jpg"), S("kept, over 2 MB", "/api/images/tmdb/original/seeded3.jpg"), S("kept, over 2 MB, a range", "/api/images/tmdb/original/seeded3.jpg", range("bytes=2000000-")), S("kept in another size only", "/api/images/tmdb/w342/seeded4.jpg"),
        S("a portal image kept", "/api/images/m.png"), S("kept, but no image", proxied("http://cdn.invalid/seed.png")), S("the port in the address", "/api/images/p.png"), S("without the port", proxied("http://tv.invalid/logos/z.png")),
      ],
    },
    {
      name: "cache off", provider: { ...portal, hostname: "tv.invalid", port: 80, providerType: "xtream" }, gb: 0,
      seeds: [{ file: relayFile("http://tv.invalid:80/logos/none.png"), b64: HEAD.gif.toString("base64"), zeros: 60, ageDays: 9 }],
      steps: [S("portal image", "/api/images/logos/z.png"), S("again", "/api/images/logos/z.png"), S("the folder is not read", "/api/images/logos/none.png"), S("TMDB is still kept", "/api/images/tmdb/w185/nocache.jpg")],
    },
    {
      name: "a playlist at home", provider: { providerType: "m3u", hostname: "portal.invalid", port: 8080, https: false, m3uUrl: "http://nas.invalid:8080/get.php?username=u&password=p", xmltvUrl: "http://192.168.1.8:34400/guide.xml" }, gb: 200,
      steps: [S("its image", proxied("http://nas.invalid:8080/logo.png")), S("not an image name", proxied("http://nas.invalid:8080/other")), S("another port", proxied("http://nas.invalid/logo.png")), S("the guide's machine", proxied("http://192.168.1.8:34400/a.png")), S("another machine at home", proxied("http://lan.invalid/x.png?m3u")), S("the portal route still names the old portal", "/api/images/logos/a.jpg?m3u")],
    },
  ];

  const root = fs.mkdtempSync(path.join(os.tmpdir(), "pc-gen-images-cache-"));
  const list = (dir: string, rel = ""): string[] => !fs.existsSync(dir) ? [] : fs.readdirSync(dir, { withFileTypes: true }).flatMap((e) => e.isDirectory() ? list(path.join(dir, e.name), `${rel}${e.name}/`) : [`${rel}${e.name}`]).sort();
  const settle = async (dir: string) => {
    for (let i = 0, last = ""; i < 100; i++) {
      await new Promise((r) => setTimeout(r, 15));
      const now = list(dir).map((f) => `${f}${fs.statSync(path.join(dir, f), { throwIfNoEntry: false })?.size}`).join();
      if (now === last && !now.includes(".part")) return;
      last = now;
    }
  };
  let total = 0;
  const out: unknown[] = [];
  for (const [i, sc] of scenarios.entries()) {
    const folder = path.join(root, String(i));
    fs.mkdirSync(folder, { recursive: true });
    await saveSetting("imageCacheFolder", folder);
    await saveSetting("imageCacheGb", sc.gb);
    Object.assign(initialConfig, sc.provider);
    for (const s of sc.seeds ?? []) {
      const file = path.join(folder, s.file);
      fs.mkdirSync(path.dirname(file), { recursive: true });
      fs.writeFileSync(file, bodyOf(s));
      const when = new Date(Date.now() - s.ageDays * 86_400_000);
      fs.utimesSync(file, when, when);
    }
    const cases = [];
    for (const step of sc.steps) {
      asked = [];
      connected = [];
      const had = await before();
      const res = await server.inject({ method: (step.method ?? "GET") as any, url: step.url, headers: step.headers });
      await settle(folder);
      // Security events are written in the background, a batch every 2 s: only a 403 makes one here.
      if (res.statusCode === 403) {
        for (let n = 0; n < 60 && (await before()) === had; n++) await new Promise((r) => setTimeout(r, 100));
      }
      const fresh = (await SecurityEvent.findAll({ offset: had, limit: 10, order: [["id", "ASC"]], raw: true })) as any[];
      const headers: Record<string, string> = {}, stamp: string[] = [];
      for (const [k, v] of Object.entries(res.headers)) {
        if (["date", "connection", "keep-alive"].includes(k)) continue;
        if (["x-iptv", "x-catalog-version", "x-home-version"].includes(k)) stamp.push(k); else headers[k] = String(v);
      }
      const enc = headers["content-encoding"];
      const body = enc === "gzip" ? zlib.gunzipSync(res.rawPayload) : enc === "deflate" ? zlib.inflateSync(res.rawPayload) : res.rawPayload;
      cases.push({
        ...step, url: step.url.replace(/&s=[\w-]{22}(?=&|$)/, (m) => (m.includes("AAAA") ? m : "&s=SIGNED")), answer: { status: res.statusCode, headers, stamp, length: body.length, sha1: sha1(body), ...(body.length < 200 && /json|text/.test(headers["content-type"] ?? "") ? { text: body.toString("utf8") } : {}) },
        asked, connected, ...(fresh.length ? { events: fresh.map((e) => ({ kind: e.kind, path: e.path, detail: e.detail })) } : {}),
      });
      total++;
      events.push(...fresh.map((e) => e.kind));
    }
    const day = Date.now() - 86_400_000;
    out.push({
      name: sc.name, gb: sc.gb, facts: upstreamFacts(), seeds: sc.seeds ?? [], cases,
      files: list(folder).map((f) => { const b = fs.readFileSync(path.join(folder, f)); return { file: f, length: b.length, sha1: sha1(b) }; }),
      touched: (sc.seeds ?? []).filter((s) => s.ageDays >= 1 && fs.statSync(path.join(folder, s.file)).mtimeMs > day).map((s) => s.file),
    });
  }

  // ── addresses ──
  const spellings = [
    "0.0.0.0", "0.1.2.3", "10.0.0.1", "10.0.0.7", "10.1.2.3", "9.255.255.255", "11.0.0.0", "100.63.255.255", "100.64.0.0", "100.64.0.1", "100.127.255.255", "100.128.0.0", "127.0.0.1", "127.0.0.2", "127.255.255.255", "128.0.0.0",
    "169.254.0.1", "169.254.1.1", "169.254.169.254", "169.253.255.255", "169.255.0.0", "172.15.255.255", "172.16.0.0", "172.20.0.4", "172.31.255.255", "172.32.0.0", "192.0.0.1", "192.0.1.0", "192.0.2.1", "192.88.99.1", "192.167.255.255", "192.168.0.0", "192.168.1.1", "192.168.1.9", "192.168.1.21", "192.168.255.255", "192.169.0.0",
    "198.17.255.255", "198.18.0.0", "198.18.0.9", "198.19.255.255", "198.20.0.0", "198.51.100.1", "203.0.113.5", "223.255.255.255", "224.0.0.1", "239.255.255.250", "240.0.0.1", "255.255.255.255", "1.1.1.1", "8.8.8.8", "93.184.216.34",
    "::", "::1", "::2", "0:0:0:0:0:0:0:1", "0000:0000:0000:0000:0000:0000:0000:0001", "::ffff:127.0.0.1", "::FFFF:127.0.0.1", "::ffff:7f00:1", "::ffff:7f00:0001", "0:0:0:0:0:ffff:7f00:1", "0:0:0:0:0:ffff:127.0.0.1", "::ffff:10.0.0.1", "::ffff:192.168.1.9", "::ffff:c0a8:109", "::ffff:8.8.8.8", "::ffff:808:808", "::ffff:0.0.0.0", "::ffff:0.0.0.1", "::ffff:0:0", "::ffff:0:1",
    "::127.0.0.1", "::7f00:1", "::8.8.8.8", "::192.168.1.9", "::1:0", "::ffff:0:127.0.0.1", "::ffff:0:7f00:1", "::ffff:0:8.8.8.8", "64:ff9b::7f00:1", "64:ff9b::127.0.0.1", "64:ff9b::192.168.1.1", "64:ff9b::8.8.8.8", "64:ff9b:1::10.0.0.1", "64:ff9b:1::8.8.8.8", "64:ff9c::10.0.0.1",
    "2002:7f00:1::", "2002:7f00:0001::1", "2002:c0a8:0109::1", "2002:808:808::1", "2002::", "fc00::1", "fd12::1", "fd12::7", "fdff:ffff::1", "fbff::1", "fe00::1", "fe7f::1", "fe80::1", "fe80::1%eth0", "fe80::1%1", "febf::1", "fec0::1", "feff::1", "ff00::1", "ff02::1", "2606:4700:4700::1111", "2001:4860:4860::8888", "2001:4860:4860::8888%eth0", "2001:db8::1", "2001:0:1::1", "1::", "1:2:3:4:5:6:7::", "::2:3:4:5:6:7:8", "1:2:3:4:5:6:7:8", "1:2:3:4:5:6:1.2.3.4", "0:0:0:0:0:1:7f00:1",
    "", " ", "x", "localhost", "127.1", "127.0.0.01", "0127.0.0.1", "0x7f.0.0.1", "2130706433", "127.0.0.1 ", " 127.0.0.1", "127.0.0.1.", "127.0.0", "256.1.1.1", "1.2.3.4.5", "[::1]", "::1%", "::1% ", "::1%a b", ":::", "1::2::3", "12345::", "::ffff:127.0.0.256", "::ffff:127.0.0.1:1", "::g", "1:2:3:4:5:6:7:8:9", "1:2:3:4:5:6:7", "10.0.0.1/8", "8.8.8.8:80", "undefined",
  ];
  const addresses = [...new Set(spellings)].map((address) => ({ address, notPublic: isNotPublicAddress(address), home: isHomeAddress(address) }));

  const hosts = [];
  const HOSTS: [string, number][] = [
    ["tv.invalid", 80], ["TV.invalid.", 80], ["tv.invalid", 9999], ["cdn.invalid", 80], ["CDN.invalid.", 443], ["cdn6.invalid", 80], ["both.invalid", 80], ["lan.invalid", 80], ["nas.invalid", 8080], ["self.invalid", 80], ["mapped.invalid", 80], ["missing.invalid", 80],
    ["192.168.1.5", 80], ["192.168.1.21", 80], ["10.0.0.7", 80], ["[fd12::7]", 80], ["127.0.0.1", 80], ["127.0.0.1", 34400], ["[::1]", 80], ["0.0.0.0", 80], ["169.254.169.254", 80], ["[fe80::1]", 80], ["1.1.1.1", 80], ["portal.invalid", 80],
  ];
  const providers: Record<string, Record<string, unknown>> = {
    public: { providerType: "stalker", hostname: "tv.invalid", port: 80, https: false, xmltvUrl: "" },
    home: { providerType: "stalker", hostname: "portal.invalid", port: 80, https: false, xmltvUrl: "" },
    self: { providerType: "xtream", hostname: "127.0.0.1", port: 80, https: false, xmltvUrl: "" },
    m3u: { providerType: "m3u", m3uUrl: "https://lists.invalid/tv.m3u", xmltvUrl: "http://127.0.0.1:34400/guide.xml" },
    none: { providerType: "m3u", m3uUrl: "", xmltvUrl: "" },
    unknown: { providerType: "stalker", hostname: "missing.invalid", port: 80, https: false, xmltvUrl: "" },
  };
  for (const [name, config] of Object.entries(providers)) for (const homeStreams of [true, false]) {
    Object.assign(initialConfig, config);
    process.env.HOME_NETWORK_STREAMS = String(homeStreams);
    const answers = [];
    for (const [host, p] of HOSTS) {
      const got = await guard.allowedAddresses(host, { port: p }).then((l) => l.map((a) => a.address), (e: any) => guard.isAddressRefused(e) ? (/Allow streams/.test(e.message) ? "refused, home" : "refused") : "unknown");
      answers.push([host, p, got]);
    }
    hosts.push({ name, homeStreams, facts: upstreamFacts(), answers });
  }

  const file = path.join(here, "images.json");
  const usedPages = Object.fromEntries(Object.entries(pages).map(([k, p]) => [k, p]));
  fs.writeFileSync(file, `{"names":${JSON.stringify(NAMES)},"dead":${JSON.stringify(DEAD)},"sent":${JSON.stringify(sent)},\n"pages":${JSON.stringify(usedPages)},\n"scenarios":[\n${out.map((s: any) => { const { cases, ...rest } = s; return `{"head":${JSON.stringify(rest)},"cases":[\n${cases.map((c: any) => JSON.stringify(c)).join(",\n")}]}`; }).join(",\n")}],\n"addresses":[\n${addresses.map((a) => JSON.stringify(a)).join(",\n")}],\n"hosts":[\n${hosts.map((h) => JSON.stringify(h)).join(",\n")}]}\n`);
  console.log(`images.json: ${total} requests, ${addresses.length} addresses, ${hosts.length * HOSTS.length} hosts, events ${JSON.stringify(events)}, ${fs.statSync(file).size} bytes`);
}

main().then(() => process.exit(0), (e) => { console.error(e); process.exit(1); });
