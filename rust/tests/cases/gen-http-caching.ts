// Writes rust/tests/cases/http-caching.json: how Node's caching of stable GET answers
// (src/infra/httpCaching.ts) wraps an answer on top of hapi's envelope: the ETag, Cache-Control
// and Vary, and the 304 for an If-None-Match that matches. rust/crates/net/src/api.rs cached() must give
// the same. The stamp headers (X-IPTV, X-Catalog-Version, X-Home-Version) are left out here:
// they are tested with the stamp; only whether each is present is kept.
// Run: node scripts/in-temp.mjs rust/tests/cases/gen-http-caching.ts
import fs from "fs";
import os from "os";
import path from "path";
import zlib from "zlib";

process.env.SQLITE_DB_PATH = fs.mkdtempSync(path.join(os.tmpdir(), "pc-gen-http-caching-"));
const here = path.dirname(new URL(import.meta.url).pathname.replace(/^\/([A-Za-z]:)/, "$1"));

const small = { success: true, data: [{ id: "1", title: "Action" }] };
const big = { success: true, data: Array.from({ length: 60 }, (_, i) => ({ id: String(i), title: `Category number ${i}` })) };
const unicode = { title: "Zoë 日本 \u0001 \"q\" </script>", n: 1.5, z: null };
const BODIES: Record<string, unknown> = { small, big, unicode };

async function main() {
  const { initDB } = await import("../../../src/db");
  await initDB();
  const Hapi = await import("@hapi/hapi");
  const { serverConfig } = await import("../../../src/config/server");
  const { registerSecurityHeaders } = await import("../../../src/infra/webApp");
  const { registerHttpCaching } = await import("../../../src/infra/httpCaching");
  const crypto = await import("crypto");
  const etagOf = (body: unknown) => `W/"${crypto.createHash("sha1").update(JSON.stringify(body)).digest("base64url").slice(0, 22)}"`;

  const server = Hapi.server({ routes: serverConfig.routes });
  let current: unknown = small;
  server.route({ method: "GET", path: "/api/v2/movie-groups", handler: () => current as object });
  registerSecurityHeaders(server);
  registerHttpCaching(server);

  const variants: { name: string; headers: (etag: string) => Record<string, string> }[] = [
    { name: "plain", headers: () => ({}) },
    { name: "origin", headers: () => ({ origin: "https://app.example.org" }) },
    { name: "gzip", headers: () => ({ "accept-encoding": "gzip, deflate, br" }) },
    { name: "match", headers: (e) => ({ "if-none-match": e }) },
    { name: "match, origin, gzip", headers: (e) => ({ "if-none-match": e, origin: "https://app.example.org", "accept-encoding": "gzip" }) },
    { name: "star", headers: () => ({ "if-none-match": "*" }) },
    { name: "in a list", headers: (e) => ({ "if-none-match": `W/"other", ${e} ,"x"` }) },
    { name: "strong form", headers: (e) => ({ "if-none-match": e.slice(2) }) },
    { name: "other", headers: () => ({ "if-none-match": 'W/"nope"' }) },
    { name: "empty", headers: () => ({ "if-none-match": "" }) },
  ];
  const cases = [];
  for (const [bodyName, body] of Object.entries(BODIES)) {
    current = body;
    const etag = etagOf(body);
    for (const v of variants) {
      const res = await server.inject({ method: "GET", url: "/api/v2/movie-groups", headers: v.headers(etag) });
      const headers: Record<string, string> = {};
      const stamp: string[] = [];
      for (const [k, val] of Object.entries(res.headers)) {
        if (k === "date") continue;
        if (["x-iptv", "x-catalog-version", "x-home-version"].includes(k)) stamp.push(k);
        else headers[k] = String(val);
      }
      const raw = res.rawPayload;
      const enc = headers["content-encoding"];
      const text = (enc === "gzip" ? zlib.gunzipSync(raw) : enc === "deflate" ? zlib.inflateSync(raw) : raw).toString("utf8");
      cases.push({ name: `${bodyName} ${v.name}`, json: JSON.stringify(body), request: v.headers(etag), answer: { status: res.statusCode, headers, stamp, body: text } });
    }
  }
  fs.writeFileSync(path.join(here, "http-caching.json"), JSON.stringify({ maxAge: 600, cases }, null, 1) + "\n");
  console.log(`${cases.length} cases`);
}

main().then(() => process.exit(0), (e) => { console.error(e); process.exit(1); });
