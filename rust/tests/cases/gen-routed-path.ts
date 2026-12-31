// Writes rust/tests/cases/routed-path.json: paths as sent, and the path hapi finds its route by (request.path), which
// rust/crates/base/src/query.rs `routed_path` must give too: the front door decides about a request by it.
// Run: node scripts/in-temp.mjs rust/tests/cases/gen-routed-path.ts
import fs from "fs";
import Hapi from "@hapi/hapi";

const every = Array.from({ length: 128 }, (_, i) => i).filter((i) => i !== 0x2e);
const code = (i: number, lower = false) => { const c = i.toString(16).padStart(2, "0"); return `%${lower ? c : c.toUpperCase()}`; };
const paths = [
  ...every.map((i) => `/a${code(i)}b`),
  ...every.filter((i) => /[A-F]/.test(code(i))).map((i) => `/a${code(i, true)}b`),
  "/%61pi/v2/movies", "/%61%70%69/admin/x", "/api/%61dmin/x", "/API/x", "/x%2ey", "/caf%c3%a9", "/%2561pi", "/a%20b%2fc%5C", "/api/images/a+b%2Bc", "/api", "/",
];

async function main() {
  const server = Hapi.server();
  server.ext("onRequest", (request, h) => h.response(request.path).type("text/plain").takeover());
  const cases = [];
  for (const path of paths) {
    const res = await server.inject({ method: "GET", url: path });
    if (res.statusCode !== 200) throw new Error(`${path}: ${res.statusCode}`);
    cases.push([path, res.payload]);
  }
  fs.writeFileSync(new URL("./routed-path.json", import.meta.url), JSON.stringify(cases) + "\n");
  console.log(`${cases.length} paths`);
}
main();
