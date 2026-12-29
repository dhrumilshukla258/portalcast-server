// Writes rust/tests/cases/refusals.json: what Node's server answers without looking anything up, for the Rust front
// door (rust/src/front.rs, rust/crates/net/src/api.rs preflight):
//   - `preflights`: hapi's answers to OPTIONS, with the server's CORS settings, security headers and answer stamp;
//   - `moves`: an install without channels or categories, where the app is sent to the refresh (here with an origin);
//   - `links`: each route that is opened with a stream link (`t`, or /player/{link}.ts), by one that is none, that nobody
//     made, or that is given twice. `events`: what goes into the security log.
// `rust`: where Rust answers differently on purpose, and why.
// Run: node scripts/in-temp.mjs rust/tests/cases/gen-refusals.ts
import fs from "node:fs";
import net from "node:net";
import os from "node:os";
import path from "node:path";
import { fileURLToPath } from "node:url";

// Nothing leaves this machine, and nothing is to be asked anyway.
net.Socket.prototype.connect = function () { throw new Error("no network here"); } as any;
const TMP = fs.mkdtempSync(path.join(os.tmpdir(), "pc-gen-refusals-"));
process.env.SQLITE_DB_PATH = TMP;
process.env.LOG_LEVEL = "silent";
for (const name of ["PORTALCAST_FRONT_TOKEN", "PORTALCAST_CONTROL_SOCKET", "PORTALCAST_CONTROL_PORT", "ALLOW_DIRECT_STREAMS"]) delete process.env[name];
const here = path.dirname(fileURLToPath(import.meta.url));

const ORIGIN = "https://app.example.org";
const asks = (method: string, more: Record<string, string> = {}) => ({ origin: ORIGIN, "access-control-request-method": method, ...more });
const wants = (headers: string) => ({ "access-control-request-headers": headers });
const PREFLIGHTS: { name: string; path: string; headers: Record<string, string>; rust?: string }[] = [
  { name: "GET", path: "/api/test/get", headers: asks("GET") },
  { name: "GET with a token", path: "/api/test/get?x=1", headers: asks("GET", wants("authorization")) },
  { name: "HEAD", path: "/api/test/get", headers: asks("HEAD") },
  { name: "POST with JSON", path: "/api/test/post", headers: asks("POST", wants("authorization,content-type")) },
  { name: "PUT", path: "/api/test/put", headers: asks("PUT", wants("Authorization, Content-Type")) },
  { name: "DELETE", path: "/api/test/delete", headers: asks("DELETE", wants("authorization")) },
  { name: "every header there may be", path: "/api/test/post", headers: asks("POST", wants("accept , authorization,content-type,if-none-match,origin")) },
  { name: "a header that may not be", path: "/api/test/post", headers: asks("POST", wants("content-type,x-own")) },
  { name: "a range", path: "/api/test/get", headers: asks("GET", wants("range")) },
  { name: "no header named", path: "/api/test/get", headers: asks("GET", wants("")) },
  { name: "an empty name among them", path: "/api/test/get", headers: asks("GET", wants("authorization,")) },
  { name: "from a file", path: "/api/test/get", headers: { ...asks("GET"), origin: "null" } },
  { name: "without an origin", path: "/api/test/get", headers: { "access-control-request-method": "GET" } },
  { name: "without a method", path: "/api/test/get", headers: { origin: ORIGIN } },
  { name: "neither", path: "/api/test/get", headers: {} },
  { name: "packed", path: "/api/test/get", headers: asks("GET", { "accept-encoding": "gzip" }) },
  { name: "a route that is not there", path: "/api/test/none", headers: asks("POST"), rust: "Rust has no list of Node's routes: it lets the request come, which gets the 404" },
];
const NOBODYS = "f".repeat(32);
const LINKS = ["/api/proxy", "/api/proxy/stream", "/live.m3u8", "/player/", "/portal/proxy", "/api/v2/download", "/api/media/info", "/api/media/subtitle",
  "/api/local/stream", "/api/local/subtitle", "/api/local/hls/index.m3u8", "/api/local/hls/seg.ts", "/api/local/jf/master.m3u8", "/api/local/jf/part"];
const HOW: Record<string, string> = { none: "", empty: "?t=", "no link": "?t=abc", "nobody's": `?t=${NOBODYS}`, twice: `?t=${NOBODYS}&t=${NOBODYS}` };

async function main() {
const { initDB, sequelize } = await import("../../../src/db");
await initDB();
const Hapi = await import("@hapi/hapi");
const { serverConfig } = await import("../../../src/config/server");
const { registerSecurityHeaders } = await import("../../../src/infra/webApp");
const { registerHttpCaching } = await import("../../../src/infra/httpCaching");
const server = Hapi.server({ routes: serverConfig.routes });
registerHttpCaching(server);
for (const method of ["GET", "POST", "PUT", "DELETE"]) server.route({ method, path: `/api/test/${method.toLowerCase()}`, handler: () => ({}) });
for (const [file, name] of [["streaming/proxy", ""], ["streaming/live", "liveRoutes"], ["streaming/portalProxy", ""], ["streaming/mediaInfo", ""], ["streaming/subtitles", "subtitleRoutes"], ["stalkerV2/downloads", "downloadRoutes"], ["stalkerV2/channels", "channelRoutes"], ["stalkerV2/movies", "movieRoutes"], ["stalkerV2/series", "seriesRoutes"], ["library/stream", "localStreamRoutes"]]) {
  const all: any = await import(`../../../src/routes/${file}.ts`);
  const routes = name ? all[name] : Object.values(all).filter((v: any) => Array.isArray(v) && v[0]?.handler).flat();
  for (const route of routes) if (!server.match(route.method, route.path)) server.route(route);
}
registerSecurityHeaders(server);

const answer = (res: any) => ({
  status: res.statusCode, body: res.payload,
  headers: Object.fromEntries(Object.entries(res.headers).filter(([k]) => k !== "date" && k !== "x-iptv").map(([k, v]) => [k, String(v)])),
  stamped: "x-iptv" in res.headers,
});
const preflights = [];
for (const c of PREFLIGHTS) preflights.push({ ...c, answer: answer(await server.inject({ method: "OPTIONS", url: c.path, headers: c.headers })) });
const moves = [];
for (const url of ["/api/v2/channels", "/api/v2/groups", "/api/v2/groups?all=true", "/api/v2/movie-groups", "/api/v2/series-groups"]) {
  moves.push({ url, answer: answer(await server.inject({ method: "GET", url, headers: { origin: ORIGIN } })) });
}
const links: any[] = [];
for (const route of LINKS) {
  for (const [how, query] of Object.entries(HOW)) {
    if (route === "/player/" && how === "twice") continue;
    const url = route === "/player/" ? `${route}${query.slice(3) || ".ts"}` : `${route}${query}`;
    const said = answer(await server.inject({ method: "GET", url, headers: { origin: ORIGIN, "user-agent": `App/${links.length}` } }));
    links.push({ route, how, url, answer: said, events: [] });
  }
}
// They are written every two seconds.
await new Promise((r) => setTimeout(r, 2500));
const [rows] = await sequelize.query("SELECT kind, userAgent FROM security_events ORDER BY id");
for (const row of rows as any[]) links[Number(row.userAgent.slice(4))].events.push(row.kind);
fs.writeFileSync(path.join(here, "refusals.json"), JSON.stringify({ preflights, moves, links }, null, 1) + "\n");
console.log(`${preflights.length} preflights, ${links.length} links`);
}
main().then(() => process.exit(0), (e) => { console.error(e); process.exit(1); });
