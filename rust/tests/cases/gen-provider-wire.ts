// Writes rust/tests/cases/provider-wire.json: one request of the Stalker client as it is on the wire, and
// what the real HTTP client (streaming/httpClient.ts, axios) makes of what comes back, for
// rust/crates/provider/src/provider_wire.rs. Also what the client's texts (Number, String, encoding) come to.
//
// The stand-in portal is a TCP server on this machine: every name leads to it (`dns.lookup` is replaced),
// so nothing leaves the machine. A case: `sends`: per request the pieces of the answer ({b64, wait: ms
// before it}, the last may say `then`: "end" | "reset" | "hold"); recorded: `asked` (the request lines
// and headers), and `got`: {status, data} or {code, status, down}, `retried`: whether the same request
// came again. The real port stands as 8080.
// Run: node scripts/in-temp.mjs rust/tests/cases/gen-provider-wire.ts
import crypto from "crypto";
import dns from "dns";
import fs from "fs";
import net from "net";
import os from "os";
import path from "path";
import zlib from "zlib";

process.env.SQLITE_DB_PATH = fs.mkdtempSync(path.join(os.tmpdir(), "pc-gen-provider-wire-"));
process.env.JWT_SECRET = crypto.randomBytes(24).toString("hex");
process.env.LOG_LEVEL = "silent";
process.env.PROVIDER_TIMEOUT = "1000";
process.env.API_RETRIES = "0"; // one retry all the same: it tells what is tried again
for (const name of ["HOME_NETWORK_STREAMS", "PORTALCAST_FRONT_TOKEN", "HTTP_PROXY", "HTTPS_PROXY", "ALL_PROXY", "http_proxy", "https_proxy", "all_proxy"]) delete process.env[name];
const here = path.dirname(new URL(import.meta.url).pathname.replace(/^\/([A-Za-z]:)/, "$1"));

const NAMES = ["portal.invalid", "sub.portal.invalid", "other.invalid"];
(dns as any).lookup = (name: string, options: any, callback: any) => {
  if (typeof options === "function") { callback = options; options = {}; }
  const list = net.isIP(name) ? [name] : NAMES.includes(name) ? ["127.0.0.1"] : null;
  if (!list) return callback(Object.assign(new Error(`getaddrinfo ENOTFOUND ${name}`), { code: "ENOTFOUND" }));
  const all = list.map((address) => ({ address, family: net.isIP(address) }));
  if (options?.all) callback(null, all); else callback(null, all[0].address, all[0].family);
};

type Then = "end" | "reset" | "hold";
interface Piece { data: Buffer; wait?: number; then?: Then }
const text = (t: string, more: Partial<Piece> = {}): Piece => ({ data: Buffer.from(t), ...more });
const answer = (body: string | Buffer, headers: string[] = [], status = "200 OK"): Piece => {
  const b = Buffer.from(body as any);
  return { data: Buffer.concat([Buffer.from([`HTTP/1.1 ${status}`, ...headers, `Content-Length: ${b.length}`, "", ""].join("\r\n")), b]) };
};
const chunked = (parts: string[], end = true): Piece => text(`HTTP/1.1 200 OK\r\nTransfer-Encoding: chunked\r\n\r\n${parts.map((p) => `${Buffer.byteLength(p).toString(16)}\r\n${p}\r\n`).join("")}${end ? "0\r\n\r\n" : ""}`);
const JSON1 = '{"js":[{"id":"1","title":"Caf\\u00e9 \\/ é"}]}';
const to = (where: string, status = "302 Found") => answer("moved", [`Location: ${where}`], status);

const cases: [string, Piece[][]][] = [
  ["JSON", [[answer(JSON1, ["Content-Type: text/javascript;charset=UTF-8"])]]],
  ["JSON, with a mark before it", [[answer(Buffer.concat([Buffer.from([0xef, 0xbb, 0xbf]), Buffer.from(JSON1)]))]]],
  ["bytes that are not UTF-8", [[answer(Buffer.from('{"js":"Caf\xe9 \xf0\x9f\x98!"}', "latin1"))]]],
  ["a page", [[answer("<html>\u0007\u2028\"x\"\\</html>")]]],
  ["nothing", [[answer("")]]],
  ["204", [[text("HTTP/1.1 204 No Content\r\n\r\n")]]],
  ["chunked", [[chunked([JSON1.slice(0, 20), JSON1.slice(20)])]]],
  ["until the connection ends", [[text(`HTTP/1.1 200 OK\r\nConnection: close\r\n\r\n${JSON1}`, { then: "end" })]]],
  ["HTTP/1.0", [[text(`HTTP/1.0 200 OK\r\n\r\n${JSON1}`, { then: "end" })]]],
  ["gzip", [[answer(zlib.gzipSync(JSON1), ["Content-Encoding: gzip"])]]],
  ["gzip, in capitals", [[answer(zlib.gzipSync(JSON1), ["Content-Encoding: GZIP"])]]],
  ["gzip said, zlib sent", [[answer(zlib.deflateSync(JSON1), ["Content-Encoding: gzip"])]]],
  ["gzip said, plain sent", [[answer(JSON1, ["Content-Encoding: gzip"])]]],
  ["gzip sent, not said", [[answer(zlib.gzipSync("ab"))]]],
  ["gzip cut short inside", [[answer(zlib.gzipSync(JSON1.repeat(1)).subarray(0, 40), ["Content-Encoding: gzip"])]]],
  ["gzip, empty", [[answer("", ["Content-Encoding: gzip"])]]],
  ["deflate", [[answer(zlib.deflateSync(JSON1), ["Content-Encoding: deflate"])]]],
  ["deflate without its header", [[answer(zlib.deflateRawSync(JSON1), ["Content-Encoding: deflate"])]]],
  ["br", [[answer(zlib.brotliCompressSync(JSON1), ["Content-Encoding: br"])]]],
  ["identity", [[answer(JSON1, ["Content-Encoding: identity"])]]],
  ["401", [[answer("no", [], "401 Unauthorized")]]],
  ["429 with a time", [[answer("", ["Retry-After: 12"], "429 Too Many Requests")]]],
  ["500", [[answer("oops", [], "500 Internal Server Error")]]],
  ["sent on, the same host", [[to("/c/portal.php?x=1")], [answer(JSON1)]]],
  ["sent on, a name below", [[to("http://sub.portal.invalid:PORT/b.php", "301 Moved")], [answer(JSON1)]]],
  ["sent on to another host, and back", [[to("http://other.invalid:PORT/b.php", "307 Temporary Redirect")], [to("http://portal.invalid:PORT/c.php")], [answer(JSON1)]]],
  ["sent on without an address", [[answer("x", [], "302 Found")]]],
  ["304", [[text("HTTP/1.1 304 Not Modified\r\n\r\n")]]],
  ["sent on without end", [[to("/again")]]],
  ["hung up before an answer", [[text("", { then: "end" })]]],
  ["reset before an answer", [[text("", { then: "reset" })]]],
  ["hung up in the headers", [[text("HTTP/1.1 200 OK\r\nContent-", { then: "end" })]]],
  ["cut in the body", [[text(`HTTP/1.1 200 OK\r\nContent-Length: 500\r\n\r\n${JSON1}`, { then: "end" })]]],
  ["cut in the chunks", [[{ ...chunked([JSON1], false), then: "end" }]]],
  ["reset in the body", [[text(`HTTP/1.1 200 OK\r\nContent-Length: 500\r\n\r\n${JSON1}`), text("", { wait: 100, then: "reset" })]]],
  ["cut in a packed body", [[text("HTTP/1.1 200 OK\r\nContent-Encoding: gzip\r\nContent-Length: 500\r\n\r\n"), { data: zlib.gzipSync(JSON1).subarray(0, 30), then: "end" }]]],
  ["not HTTP", [[text("SSH-2.0-nothing\r\n\r\n", { then: "end" })]]],
  ["no answer", [[text("", { then: "hold" })]]],
  ["silent in the body", [[text(`HTTP/1.1 200 OK\r\nContent-Length: 500\r\n\r\n${JSON1}`, { then: "hold" })]]],
  ["slower than the limit in all, never silent for so long", [[text("HTTP/1.1 200 OK\r\nConnection: close\r\n\r\n"), text(JSON1.slice(0, 5), { wait: 600 }), text(JSON1.slice(5, 9), { wait: 600 }), text(JSON1.slice(9), { wait: 600, then: "end" })]]],
];

async function main() {
  const { initDB } = await import("@/db");
  await initDB();
  const { initialConfig } = await import("@/config/server");
  const { httpClient } = await import("@/streaming/httpClient");
  const { StalkerAPI, cameAsBr } = await import("@/providers/stalker");
  const { isProviderDown } = await import("@/streaming/providerDown");
  Math.random = () => 0;

  let script: Piece[][] = [];
  let asked: { line: string; headers: [string, string][] }[] = [];
  const server = net.createServer((socket) => {
    let held = "";
    socket.on("error", () => undefined);
    socket.on("data", async (chunk) => {
      held += chunk.toString("latin1");
      const end = held.indexOf("\r\n\r\n");
      if (end < 0) return;
      const [line, ...rest] = held.slice(0, end).split("\r\n");
      held = held.slice(end + 4);
      const n = asked.length;
      asked.push({ line, headers: rest.map((h) => [h.slice(0, h.indexOf(":")), h.slice(h.indexOf(":") + 1).trim()]) });
      for (const piece of script[Math.min(n, script.length - 1)]) {
        if (piece.wait) await new Promise((r) => setTimeout(r, piece.wait));
        if (piece.data.length) socket.write(Buffer.from(piece.data.toString("latin1").replaceAll("PORT", String(port)), "latin1"));
        if (piece.then === "end") socket.end();
        if (piece.then === "reset") socket.resetAndDestroy();
      }
    });
  });
  await new Promise<void>((r) => server.listen(0, "127.0.0.1", r));
  const port = (server.address() as net.AddressInfo).port;
  Object.assign(initialConfig, { hostname: "portal.invalid", port, contextPath: "stalker_portal", mac: "00:1A:79:00:00:01", serialNumber: "SN 7", stbType: "MAG254", providerType: "stalker" });
  const api: any = new StalkerAPI();
  const PARAMS = { type: "itv", action: "create_link", cmd: "ffrt http://localhost/ch/71_ a+b&é/$,:~!()*", none: undefined, nil: null, empty: "" };
  const ask = async () => {
    const config = api._getAxiosRequestConfig({}, "a session", { referrer: api.getBaseUrl() });
    return httpClient.request({ url: `${api.getBaseUrl()}${api.getPhpUrl()}`, params: PARAMS, method: "GET", headers: config.headers, timeout: 1000 });
  };
  const usual = (s: string) => s.replaceAll(`:${port}`, ":8080");
  const out: any[] = [];
  for (const [name, sends] of cases) {
    script = sends;
    asked = [];
    const real = globalThis.setTimeout;
    // The wait before the second try of a 429 is ten seconds: none here.
    if (name.startsWith("429")) (globalThis as any).setTimeout = (run: any, ms: number, ...a: any[]) => real(run, ms >= 10_000 ? 0 : ms, ...a);
    let got: any, asBr = false;
    try {
      const res = await ask();
      got = { status: res.status, data: JSON.stringify(res.data) };
      asBr = cameAsBr(res);
    } catch (err: any) {
      got = { code: err.code, status: err.response?.status ?? null, down: isProviderDown(err), message: usual(String(err.message)) };
      if (err.response?.headers?.["retry-after"]) got.retry_after = err.response.headers["retry-after"];
    }
    globalThis.setTimeout = real;
    // What Node notes for Rust before the switch (stalker.ts noteSession).
    if (asBr !== (name === "br")) throw new Error(`${name}: not told whether it came as br`);
    const lines = asked.map((a) => a.line);
    // The same request again: the second half repeats the first.
    const half = lines.length / 2;
    const retried = got.code !== undefined && Number.isInteger(half) && half >= 1 && lines.slice(0, half).join() === lines.slice(half).join() && (sends.length === half || name === "sent on without end");
    if (retried) asked = asked.slice(0, half);
    if (name === "sent on without end") asked = [...asked.slice(0, 2), { line: `and ${asked.length - 2} more`, headers: [] }];
    out.push({
      name, sends: sends.map((s) => s.map((p) => ({ b64: Buffer.from(p.data.toString("latin1").replaceAll("PORT", "8080"), "latin1").toString("base64"), ...(p.wait ? { wait: p.wait } : {}), ...(p.then ? { then: p.then } : {}) }))),
      asked: asked.map((a) => ({ line: usual(a.line), headers: a.headers.map(([k, v]) => [k, usual(v)]) })), got, retried,
    });
  }
  const file = path.join(here, "provider-wire.json");
  fs.writeFileSync(file, `[\n${out.map((c) => JSON.stringify(c)).join(",\n")}\n]\n`);
  for (const c of out) console.log(c.name, "|", c.asked.map((a: any) => a.line.slice(4, 60)).slice(0, 3).join(" , "), "|", JSON.stringify(c.got).slice(0, 170), c.retried ? "RETRIED" : "");
  console.log(JSON.stringify(out[0].asked[0]), JSON.stringify(out.find((c) => c.name.includes("another host")).asked));
  process.exit(0);
}
void main().catch((e) => { console.error(e); process.exit(1); });
