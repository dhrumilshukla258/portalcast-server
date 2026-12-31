// Writes rust/tests/cases/web-app.json: requests for the web app's page and files and the
// answers Node gives them (src/infra/webApp.ts on hapi + inert, with the server's CORS
// settings), which the Rust front door (rust/crates/base/src/web_app.rs) must give too.
// Run: node scripts/in-temp.mjs rust/tests/cases/gen-web-app.ts
//
// The fixture files in ./public are written here. Last-Modified depends on the checkout, so it
// is stored as "{mtime}" (the file's own modification time).
import fs from "fs";
import path from "path";
import zlib from "zlib";
import crypto from "crypto";
import Hapi from "@hapi/hapi";
import Inert from "@hapi/inert";
import { registerSecurityHeaders, registerWebApp } from "../../../src/infra/webApp";

const root = path.join(path.dirname(new URL(import.meta.url).pathname.replace(/^\/([A-Za-z]:)/, "$1")), "public");
const words = (n: number, seed: string) => Array.from({ length: n }, (_, i) => `${seed}${i}`).join(" ");
// A 1x1 PNG and a 1x1 ICO: real images, not compressible.
const png = Buffer.from("iVBORw0KGgoAAAANSUhEUgAAAAEAAAABCAYAAAAfFcSJAAAADUlEQVR42mNk+M9QDwADhgGAWjR9awAAAABJRU5ErkJggg==", "base64");
const files: Record<string, string | Buffer> = {
  "index.html": `<!doctype html><html><head><meta charset="utf-8"><title>PortalCast</title></head><body><div id="root"></div><!-- ${words(200, "page")} --></body></html>\n`,
  "assets/index-AbCdEf12.js": `export const words = "${words(300, "w")}";\n`,
  "assets/index-AbCdEf12.css": `body{background:#000}\n`,
  "assets/plain.js": `console.log("${words(250, "p")}");\n`,
  "sw.js": `self.addEventListener("install",()=>{});/* ${words(200, "sw")} */\n`,
  "favicon.ico": Buffer.concat([Buffer.from([0, 0, 1, 0, 1, 0, 1, 1, 0, 0, 1, 0, 32, 0]), Buffer.alloc(1200, 7)]),
  "pwa-64x64.png": Buffer.concat([png, Buffer.alloc(1500, 1)]),
  "portalcast-icon.svg": `<svg xmlns="http://www.w3.org/2000/svg"><!-- ${words(200, "svg")} --></svg>\n`,
  "manifest.webmanifest": `{"name":"PortalCast","short_name":"PortalCast","icons":[]}\n`,
  "intro-tone.wav": Buffer.alloc(64, 0),
};
for (const [name, body] of Object.entries(files)) {
  fs.mkdirSync(path.dirname(path.join(root, name)), { recursive: true });
  fs.writeFileSync(path.join(root, name), body);
}

const GZ = "gzip, deflate, br";
const sha1 = (b: Buffer) => crypto.createHash("sha1").update(b).digest("hex");
const indexEtag = `"${sha1(Buffer.from(files["index.html"] as string))}"`;
const cssEtag = `"${sha1(Buffer.from(files["assets/index-AbCdEf12.css"] as string))}"`;
const pngEtag = `"${sha1(files["pwa-64x64.png"] as Buffer)}"`;
const jsEtag = `"${sha1(Buffer.from(files["assets/index-AbCdEf12.js"] as string))}"`;

type Req = { method: "GET" | "HEAD"; url: string; headers?: Record<string, string> };
const requests: Req[] = [
  { method: "GET", url: "/" },
  { method: "GET", url: "/", headers: { "accept-encoding": GZ } },
  { method: "GET", url: "/movies/123", headers: { "accept-encoding": GZ } },
  { method: "GET", url: "/deep/dir/", headers: { "accept-encoding": "gzip" } },
  { method: "GET", url: "/robots.txt" },
  { method: "GET", url: "/intro-tone.wav" },
  { method: "GET", url: "/assets" },
  { method: "GET", url: "/assets/index-AbCdEf12.js", headers: { "accept-encoding": GZ } },
  { method: "GET", url: "/assets/index-AbCdEf12.js" },
  { method: "GET", url: "/assets/index-AbCdEf12.css", headers: { "accept-encoding": GZ } },
  { method: "GET", url: "/assets/plain.js", headers: { "accept-encoding": GZ } },
  { method: "GET", url: "/sw.js", headers: { "accept-encoding": GZ } },
  { method: "GET", url: "/favicon.ico", headers: { "accept-encoding": GZ } },
  { method: "GET", url: "/pwa-64x64.png", headers: { "accept-encoding": GZ } },
  { method: "GET", url: "/portalcast-icon.svg", headers: { "accept-encoding": GZ } },
  { method: "GET", url: "/manifest.webmanifest", headers: { "accept-encoding": GZ } },
  { method: "HEAD", url: "/" },
  { method: "HEAD", url: "/assets/index-AbCdEf12.js", headers: { "accept-encoding": GZ } },
  { method: "GET", url: "/", headers: { origin: "http://tv.example" } },
  { method: "GET", url: "/assets/plain.js", headers: { origin: "http://tv.example", "accept-encoding": "gzip" } },
  { method: "GET", url: "/", headers: { "if-none-match": indexEtag } },
  { method: "GET", url: "/", headers: { "if-none-match": `"nope", ${indexEtag}` } },
  { method: "GET", url: "/", headers: { "if-none-match": "*" } },
  { method: "GET", url: "/", headers: { "if-none-match": `W/${indexEtag}` } },
  { method: "GET", url: "/", headers: { "if-none-match": indexEtag.replace(/"$/, '-gzip"'), "accept-encoding": "gzip" } },
  { method: "GET", url: "/assets/index-AbCdEf12.js", headers: { "if-none-match": jsEtag.replace(/"$/, '-gzip"'), "accept-encoding": "gzip" } },
  { method: "GET", url: "/assets/index-AbCdEf12.js", headers: { "if-none-match": jsEtag, "accept-encoding": "gzip" } },
  { method: "GET", url: "/", headers: { "if-modified-since": "Fri, 01 Jan 2100 00:00:00 GMT" } },
  { method: "GET", url: "/", headers: { "if-modified-since": "Thu, 01 Jan 1970 00:00:00 GMT" } },
  { method: "GET", url: "/", headers: { "if-modified-since": "garbage" } },
  { method: "GET", url: "/", headers: { "if-none-match": `"nope"`, "if-modified-since": "Fri, 01 Jan 2100 00:00:00 GMT" } },
  { method: "GET", url: "/", headers: { "accept-encoding": "deflate" } },
  { method: "GET", url: "/", headers: { "accept-encoding": "br" } },
  { method: "GET", url: "/", headers: { "accept-encoding": "x-gzip" } },
  { method: "GET", url: "/", headers: { "accept-encoding": "gzip;q=0, deflate;q=0.5" } },
  { method: "GET", url: "/", headers: { "accept-encoding": "deflate;q=0.5, gzip;q=0.5" } },
  { method: "GET", url: "/", headers: { "accept-encoding": "identity;q=1, gzip;q=0.9" } },
  { method: "GET", url: "/", headers: { "accept-encoding": "*" } },
  { method: "GET", url: "/", headers: { "accept-encoding": "gzip;q=1;x=2" } },
  { method: "GET", url: "/", headers: { "accept-encoding": "GZIP" } },
  { method: "GET", url: "/", headers: { "accept-encoding": "" } },
  { method: "GET", url: "/assets/index-AbCdEf12.css", headers: { "if-none-match": cssEtag, "accept-encoding": "gzip" } },
  { method: "GET", url: "/assets/index-AbCdEf12.css", headers: { "if-none-match": cssEtag } },
  { method: "HEAD", url: "/assets/index-AbCdEf12.css", headers: { "accept-encoding": "gzip" } },
  { method: "GET", url: "/", headers: { "if-none-match": `W/${indexEtag}`, "accept-encoding": "gzip" } },
  { method: "GET", url: "/", headers: { "if-none-match": `W/${indexEtag.replace(/"$/, '-gzip"')}`, "accept-encoding": "gzip" } },
  { method: "GET", url: "/", headers: { "if-none-match": indexEtag.replace(/"$/, '-deflate"'), "accept-encoding": "gzip" } },
  { method: "GET", url: "/", headers: { "if-none-match": `${indexEtag} ,"x"` } },
  { method: "HEAD", url: "/", headers: { "if-modified-since": "Fri, 01 Jan 2100 00:00:00 GMT" } },
  { method: "GET", url: "/pwa-64x64.png", headers: { "if-none-match": pngEtag, "accept-encoding": "gzip" } },
  { method: "GET", url: "/index.html" },
  { method: "GET", url: "/Assets/Index-AbCdEf12.JS" },
  { method: "GET", url: "/contentManager" },
  // A path from the root of the disk is no file of the web app.
  { method: "GET", url: "//assets/plain.js" },
  { method: "GET", url: "//index.js", headers: { "accept-encoding": "gzip" } },
];

const IGNORED = new Set(["date", "connection", "transfer-encoding", "content-length"]);

async function main() {
  const server = Hapi.server({ routes: { cors: { origin: ["*"], additionalExposedHeaders: ["ETag"] }, state: { parse: false, failAction: "ignore" } } });
  await server.register(Inert);
  registerWebApp(server, root);
  registerSecurityHeaders(server);
  const cases = [];
  for (const req of requests) {
    const res = await server.inject({ method: req.method, url: req.url, headers: req.headers ?? {} });
    const headers: Record<string, string> = {};
    for (const [k, v] of Object.entries(res.headers)) {
      if (IGNORED.has(k)) continue;
      headers[k] = k === "last-modified" ? "{mtime}" : String(v);
    }
    const raw = res.rawPayload;
    const enc = String(res.headers["content-encoding"] ?? "");
    const body = enc === "gzip" ? zlib.gunzipSync(raw) : enc === "deflate" ? zlib.inflateSync(raw) : raw;
    cases.push({ ...req, headers: req.headers ?? {}, status: res.statusCode, answer: headers, bodySha1: sha1(body), bodyLength: body.length });
  }
  fs.writeFileSync(new URL("./web-app.json", import.meta.url), JSON.stringify(cases, null, 1) + "\n");
  console.log(`${cases.length} cases`);
}
main();
