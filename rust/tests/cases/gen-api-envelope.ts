// Writes rust/tests/cases/api-envelope.json: how hapi wraps a JSON answer of an /api route
// (status, headers, compression) with the server's CORS settings and security headers, which
// the Rust front door's own API answers (rust/crates/net/src/api.rs) must match. The X-IPTV /
// X-Catalog-Version / X-Home-Version headers are left out here: they come from the answer stamp
// (Node's values, sent to Rust) and are tested with it.
// Run: node scripts/in-temp.mjs rust/tests/cases/gen-api-envelope.ts
import fs from "fs";
import path from "path";
import zlib from "zlib";
import Hapi from "@hapi/hapi";
import { serverConfig } from "../../../src/config/server";
import { registerSecurityHeaders } from "../../../src/infra/webApp";

const here = path.dirname(new URL(import.meta.url).pathname.replace(/^\/([A-Za-z]:)/, "$1"));

// Answers as the auth routes give them: an object (200), or h.response(object).code(n).
const big = { items: Array.from({ length: 60 }, (_, i) => ({ id: i, name: `item number ${i}` })) };
const answers: Record<string, { status: number; body: unknown }> = {
  ok: { status: 200, body: { success: true } },
  tokens: { status: 200, body: { accessToken: "a".repeat(300), refreshToken: "b".repeat(320) } },
  bad: { status: 400, body: { error: "Missing refresh token" } },
  unauthorized: { status: 401, body: { error: "Invalid or expired refresh token" } },
  forbidden: { status: 403, body: { error: "Your account is disabled. Please contact the administrator." } },
  failed: { status: 500, body: { error: "Internal Server Error" } },
  big: { status: 200, body: big },
  unicode: { status: 200, body: { name: "Zoë 日本 \u0001 \"q\" </script>", n: 1.5, z: null } },
};

const server = Hapi.server({ routes: serverConfig.routes });
for (const [name, a] of Object.entries(answers)) {
  for (const method of ["GET", "POST"]) {
    server.route({
      method,
      path: `/api/test/${name}`,
      handler: (_request, h) => (a.status === 200 && name !== "big" ? (a.body as object) : h.response(a.body as object).code(a.status)),
    });
  }
}
registerSecurityHeaders(server);

type Req = { method: "GET" | "POST"; answer: string; headers: Record<string, string> };
const variants: Record<string, string>[] = [
  {},
  { origin: "https://app.example.org" },
  { "accept-encoding": "gzip, deflate, br" },
  { "accept-encoding": "deflate" },
  { origin: "https://app.example.org", "accept-encoding": "gzip" },
  { "accept-encoding": "identity;q=0" },
];
const requests: Req[] = [];
for (const answer of Object.keys(answers)) {
  for (const method of ["POST", "GET"] as const) {
    for (const headers of variants) requests.push({ method, answer, headers });
  }
}

async function main() {
const cases = [];
for (const r of requests) {
  const res = await server.inject({
    method: r.method,
    url: `/api/test/${r.answer}`,
    headers: r.method === "POST" ? { ...r.headers, "content-type": "application/json" } : r.headers,
    payload: r.method === "POST" ? "{}" : undefined,
  });
  const headers: Record<string, string> = {};
  for (const [k, v] of Object.entries(res.headers)) if (k !== "date") headers[k] = String(v);
  const raw = res.rawPayload;
  const encoding = headers["content-encoding"];
  const body = encoding === "gzip" ? zlib.gunzipSync(raw) : encoding === "deflate" ? zlib.inflateSync(raw) : raw;
  cases.push({ request: r, answer: { status: res.statusCode, headers, body: body.toString("utf8") } });
}
const out = { answers, cases };
fs.writeFileSync(path.join(here, "api-envelope.json"), JSON.stringify(out, null, 1) + "\n");
console.log(`${cases.length} cases`);
}
main().then(() => process.exit(0), (e) => { console.error(e); process.exit(1); });
