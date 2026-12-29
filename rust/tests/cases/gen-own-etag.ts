// Writes rust/tests/cases/own-etag.json: an answer that sets its own ETag (Home, routes/discover
// index.ts h.response(body).etag(..)) as hapi sends it: the tag with the encoding in it, and the 304
// for an If-None-Match that matches. `year`: as httpCaching.ts marks a Home asked at its current
// version (that branch, copied here: it needs a catalog version). rust/crates/net/src/api.rs tagged() must give
// the same. The stamp headers are left out, as in gen-http-caching.ts.
// Run: node scripts/in-temp.mjs rust/tests/cases/gen-own-etag.ts
import fs from "fs";
import os from "os";
import path from "path";
import zlib from "zlib";

process.env.SQLITE_DB_PATH = fs.mkdtempSync(path.join(os.tmpdir(), "pc-gen-own-etag-"));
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
  const tagOf = (body: unknown) => crypto.createHash("sha1").update(JSON.stringify(body)).digest("base64url").slice(0, 22);

  const server = Hapi.server({ routes: serverConfig.routes });
  let current: unknown = small;
  let year = false;
  server.route({
    method: "GET", path: "/api/v2/home",
    handler: (_request, h) => {
      const res = h.response(current as object).etag(tagOf(current));
      if (year) { res.header("Cache-Control", "private, max-age=31536000, immutable"); res.header("Vary", "Authorization"); }
      return res;
    },
  });
  registerSecurityHeaders(server);
  registerHttpCaching(server);

  const variants: { name: string; headers: (tag: string) => Record<string, string> }[] = [
    { name: "plain", headers: () => ({}) },
    { name: "origin", headers: () => ({ origin: "https://app.example.org" }) },
    { name: "gzip", headers: () => ({ "accept-encoding": "gzip, deflate, br" }) },
    { name: "deflate", headers: () => ({ "accept-encoding": "deflate" }) },
    { name: "match", headers: (t) => ({ "if-none-match": `"${t}"` }) },
    { name: "match, gzip", headers: (t) => ({ "if-none-match": `"${t}-gzip"`, "accept-encoding": "gzip" }) },
    { name: "match without the encoding, gzip, origin", headers: (t) => ({ "if-none-match": `"${t}"`, "accept-encoding": "gzip", origin: "https://app.example.org" }) },
    { name: "match with an encoding, none now", headers: (t) => ({ "if-none-match": `"${t}-gzip"` }) },
    { name: "match with another encoding", headers: (t) => ({ "if-none-match": `"${t}-deflate"`, "accept-encoding": "gzip" }) },
    { name: "weak", headers: (t) => ({ "if-none-match": `W/"${t}"` }) },
    { name: "weak, gzip", headers: (t) => ({ "if-none-match": `W/"${t}"`, "accept-encoding": "gzip" }) },
    { name: "weak with its encoding, gzip", headers: (t) => ({ "if-none-match": `W/"${t}-gzip"`, "accept-encoding": "gzip" }) },
    { name: "in a list", headers: (t) => ({ "if-none-match": `"zzz" , "${t}"` }) },
    { name: "star", headers: () => ({ "if-none-match": "*" }) },
    { name: "other", headers: () => ({ "if-none-match": '"nope"' }) },
    { name: "empty", headers: () => ({ "if-none-match": "" }) },
  ];
  const cases = [];
  for (const [bodyName, body] of Object.entries(BODIES)) {
    current = body;
    const tag = tagOf(body);
    for (const y of [false, true]) for (const v of variants) {
      year = y;
      const res = await server.inject({ method: "GET", url: "/api/v2/home", headers: v.headers(tag) });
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
      cases.push({ name: `${bodyName} ${v.name}${y ? ", a year" : ""}`, json: JSON.stringify(body), year, request: v.headers(tag), answer: { status: res.statusCode, headers, stamp, body: text } });
    }
  }
  fs.writeFileSync(path.join(here, "own-etag.json"), JSON.stringify({ cases }, null, 1) + "\n");
  console.log(`${cases.length} cases`);
}

main().then(() => process.exit(0), (e) => { console.error(e); process.exit(1); });
