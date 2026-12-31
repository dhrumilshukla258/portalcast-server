// Writes rust/tests/cases/routed-path.json: paths as sent, and the path hapi finds its route by (request.path), which
// rust/crates/base/src/query.rs `routed_path` must give too: the front door decides about a request by it.
// Run: node scripts/in-temp.mjs rust/tests/cases/gen-routed-path.ts
import fs from "fs";
import net from "net";
import Hapi from "@hapi/hapi";

const every = Array.from({ length: 128 }, (_, i) => i);
const code = (i: number, lower = false) => { const c = i.toString(16).padStart(2, "0"); return `%${lower ? c : c.toUpperCase()}`; };
const paths = [
  ...every.map((i) => `/a${code(i)}b`),
  ...every.filter((i) => /[A-F]/.test(code(i))).map((i) => `/a${code(i, true)}b`),
  "/%61pi/v2/movies", "/%61%70%69/admin/x", "/api/%61dmin/x", "/API/x", "/x%2ey", "/caf%c3%a9", "/%2561pi", "/a%20b%2fc%5C", "/api/images/a+b%2Bc", "/api", "/",
  "/a/../b", "/a/%2e%2e/b", "/a/.%2E", "/a/b/.", "/..", "/../../api/x", "//x", "//../api/x", "//x/../../api/x", "/.well-known/x", "/a/..b/...",
  "/api/x\\..\\..\\y", "/\\api/x", "/a;b/../c", "/a//b", "/a/", "/a/./",
];

/** As sent: `inject` and URL parsers tidy a path first. */
const ask = (port: number, path: string) => new Promise<string>((done, failed) => {
  const socket = net.connect(port, "127.0.0.1", () => socket.write(`GET ${path} HTTP/1.1\r\nHost: x\r\nConnection: close\r\n\r\n`));
  let text = "";
  socket.on("data", (d) => (text += d)).on("error", failed).on("close", () => {
    const [head, body] = text.split("\r\n\r\n");
    head.startsWith("HTTP/1.1 200") ? done(body) : failed(new Error(`${path}: ${head}`));
  });
});

async function main() {
  const server = Hapi.server({ host: "127.0.0.1", port: 0 });
  server.ext("onRequest", (request, h) => h.response(request.path).type("text/plain").takeover());
  await server.start();
  const cases = [];
  for (const path of paths) cases.push([path, await ask(server.info.port as number, path)]);
  await server.stop();
  fs.writeFileSync(new URL("./routed-path.json", import.meta.url), JSON.stringify(cases) + "\n");
  console.log(`${cases.length} paths`);
}
main();
