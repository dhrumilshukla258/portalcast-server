// Writes rust/tests/cases/sockets.json: the live connection (rust/crates/accounts/src/live_connection.rs,
// engine_polling.rs) as src/services/SocketService.ts and the real socket.io server answer it, long
// polling only, on a temp database and a loopback port of this process.
//
// A case is a list of steps. What each app is told after a step is in `heard` (its packets, as one GET
// gives them), and `alive` names the sessions the server still has. `status` 0: Node cut the connection
// instead of answering; `closing`: sessions Node has given up, whose next GET is answered with a close
// packet (Rust has forgotten them by then). Session ids, socket ids and tokens stand as {sid:tv}, {socket:tv}, {token:viewer};
// tokens are made anew by each run, from `tokens`. The case "the real client" is what socket.io-client
// itself sent, with the options of the web app: it is taken from ../portalcast-webui/node_modules, and
// this fails without it. Run: node scripts/in-temp.mjs rust/tests/cases/gen-sockets.ts
import assert from "node:assert/strict";
import crypto from "node:crypto";
import fs from "node:fs";
import http from "node:http";
import os from "node:os";
import path from "node:path";
import { createRequire } from "node:module";
import { fileURLToPath } from "node:url";

const here = path.dirname(fileURLToPath(import.meta.url));
const FRONT = crypto.randomBytes(32).toString("hex");
const DATA = fs.mkdtempSync(path.join(os.tmpdir(), "pc-gen-sockets-"));
process.env.SQLITE_DB_PATH = DATA;
process.env.JWT_SECRET = crypto.randomBytes(32).toString("hex");
process.env.PORTALCAST_FRONT_TOKEN = FRONT; // the door exists: it names the peer
process.env.LOG_LEVEL = "fatal";
for (const name of ["ALLOWED_ORIGINS", "PORTALCAST_CONTROL_SOCKET", "PORTALCAST_CONTROL_PORT", "TRUSTED_PROXIES", "RUST_LEAVE"]) delete process.env[name];

const SEP = "\x1e";
const NOW = 1_766_400_000_000;
const js = (o: unknown) => JSON.stringify(o);
const sleep = (ms: number) => new Promise((r) => setTimeout(r, ms));
const ev = (name: string, ...args: unknown[]) => `42${js([name, ...args])}`;

const ACCOUNTS = [
  { id: 1, role: "user", active: true }, { id: 2, role: "admin", active: true }, { id: 3, role: "user", active: true },
  { id: 4, role: "user", active: false }, { id: 5, role: "admin", active: true },
];
const HOUR = 3600;
const TOKENS: Record<string, { fields: Record<string, unknown>; expiresIn: number }> = {
  viewer: { fields: { userId: 1, email: "v@example.com", role: "user" }, expiresIn: HOUR },
  admin: { fields: { userId: 2, email: "a@example.com", role: "admin" }, expiresIn: HOUR },
  other: { fields: { userId: 3, email: "o@example.com", role: "user" }, expiresIn: HOUR },
  off: { fields: { userId: 4, email: "f@example.com", role: "user" }, expiresIn: HOUR },
  admin2: { fields: { userId: 5, email: "b@example.com", role: "admin" }, expiresIn: HOUR },
  gone: { fields: { userId: 99, email: "g@example.com", role: "admin" }, expiresIn: HOUR },
  // It says admin; the account does not.
  claims: { fields: { userId: 1, email: "v@example.com", role: "admin" }, expiresIn: HOUR },
  password: { fields: { role: "admin" }, expiresIn: HOUR },
  nobody: { fields: { role: "user" }, expiresIn: HOUR },
  refresh: { fields: { userId: 1, type: "refresh", clientType: "web" }, expiresIn: HOUR },
  expired: { fields: { userId: 1, email: "v@example.com", role: "user" }, expiresIn: -10 },
};
const tok = (who: string) => ({ token: `{token:${who}}` });
const join = (who: string) => ev("join_user_room", tok(who));
const device = (id: string, name: string, type = "receiver") => ev("register", { id, name, type });

type Step =
  | { open: string; peer?: string }
  | { post: string; bodies: string[] }
  | { wait: string }
  | { ask: { method: string; query: string; headers?: Record<string, string>; body?: string } }
  | { push: { room: string; event: string; data: unknown } }
  | { account: { id: number; role: string; active: boolean } }
  | { recheck: true };
const open = (who: string, peer?: string): Step[] => [{ open: who, peer }, { post: who, bodies: ["40"] }];
const say = (who: string, ...packets: string[]): Step => ({ post: who, bodies: [packets.join(SEP)] });
const ask = (method: string, query: string, headers?: Record<string, string>, body?: string): Step => ({ ask: { method, query, headers, body } });
const push = (room: string, event: string, data: unknown): Step => ({ push: { room, event, data } });
const LINE = { level: "info", message: "a \"line\"\n\u001b[32mé", timestamp: "2026-12-22T10:00:00.000Z" };
const PORTAL = { timestamp: "2026-12-22T10:00:00.000Z", category: "live", outcome: "success", statusCode: 200 };
const everything: Step[] = [
  push("signed-in", "config_changed", { timestamp: NOW, hash: "abc" }), push("user:1", "preferences_changed", { preferences: { z: 1, a: ["é", null] } }),
  push("user:3", "preferences_changed", { preferences: {} }), push("logging", "server_log", LINE), push("portal-metrics", "portal_request", PORTAL),
];

const CASES: { name: string; steps: Step[] }[] = [
  { name: "as the web app: registering first, signing in after", steps: [
    ...open("tv", "203.0.113.1"), say("tv", device("tv-1", "TV (tv-1)"), ev("get_receivers"), ev("get_active_devices")), ...everything,
    say("tv", device("tv-1", "Mara (tv-1)"), join("viewer")), say("tv", ev("get_receivers")),
    ...open("phone", "2001:db8::7"), say("phone", join("viewer")), say("phone", device("phone-1", "Phone", "controller")), say("phone", ev("get_receivers"), ev("get_active_devices")),
    say("phone", ev("cast_command", { targetDeviceId: "tv-1", command: "play", payload: { title: "Zoë \u2028 \\ \"x\"", n: 1.5, list: [1, null, true, {}], playbackInfo: { currentTime: 12.25, muted: false } } })),
    ...everything,
    ...open("desk", "192.0.2.9"), say("desk", join("admin")), say("desk", ev("get_receivers"), ev("get_active_devices")), say("desk", ev("start_logging", tok("admin")), ev("start_portal_metrics", tok("admin"))), ...everything,
    say("desk", ev("stop_logging")), ...everything, say("desk", ev("stop_portal_metrics")), ...everything,
    say("phone", "41"), say("phone", "1"), say("tv", "1"), say("desk", ev("get_active_devices")),
  ] },
  { name: "nobody signed in: told nothing, whatever they bring", steps: [
    ...open("tv"), say("tv", device("tv-1", "TV"), join("viewer")), ...open("stranger"), say("stranger", device("tv-1", "x")),
    ...["off", "gone", "nobody", "refresh", "expired"].map((who) => say("stranger", join(who))),
    say("stranger", ev("join_user_room")), say("stranger", ev("join_user_room", {})), say("stranger", ev("join_user_room", { token: 5 })), say("stranger", ev("join_user_room", { token: "a.b.c" })), say("stranger", ev("join_user_room", { token: "" })),
    say("stranger", ev("join_user_room", "text")),
    say("stranger", ev("get_receivers"), ev("get_active_devices"), ev("cast_command", { targetDeviceId: "tv-1", command: "play", payload: {} })),
    say("stranger", ev("start_logging", tok("viewer")), ev("start_portal_metrics", tok("claims"))), ...everything,
    say("stranger", ev("stop_logging"), ev("unknown_event", 1, 2), ev("error", "x"), ev("message")), say("stranger", ev("get_receivers")),
  ] },
  { name: "the admin password's token, and an account that only says it is an admin's", steps: [
    ...open("one"), say("one", device("d1", "One"), join("password")), ...open("two"), say("two", join("claims")), say("two", device("d2", "Two")), say("one", ev("get_active_devices")), say("two", ev("get_active_devices")), ...everything,
    { recheck: true }, say("one", ev("get_receivers")),
  ] },
  { name: "devices: replaced, renamed, cut, odd", steps: [
    ...open("a"), say("a", join("viewer")), ...open("b"), say("b", join("other")), say("a", device("x", "A")), say("b", device("y", "B", "controller")), say("a", device("x2", "A2")), say("a", device("x2", "A3")),
    say("b", device("x2", "taken")), say("a", ev("get_active_devices")), say("a", device("z", "")), say("a", device("", "no id")), say("a", ev("register")), say("a", ev("register", null)), say("a", ev("register", [1])),
    say("a", ev("register", { id: 5, name: "n" })), say("a", ev("register", { id: "n" })), say("a", ev("register", { id: "p", name: "no type" })), say("a", ev("register", { id: "p", name: "é\u0001\u007f\u2028\"\\/", type: 7 })),
    say("a", device("i".repeat(140), "n".repeat(260))), say("b", ev("cast_command", { targetDeviceId: "i".repeat(140), command: "x" })), say("b", ev("cast_command", { targetDeviceId: "i".repeat(100), command: "x" })),
    say("a", `42["register",{"id":"first","name":"N","type":"receiver","id":"\\u006cast"}]`), say("a", "1"), say("b", ev("get_active_devices")),
  ] },
  { name: "casting: what is passed on", steps: [
    ...open("tv"), say("tv", device("tv", "TV"), join("viewer")), ...open("p"), say("p", join("other")),
    ...[{ command: "play", payload: null }, { command: "play" }, { payload: 5 }, {}, { command: { a: [1] }, payload: "\ud83d", extra: 1 }, { command: null, payload: [] }].map((c) => say("p", ev("cast_command", { targetDeviceId: "tv", ...c }))),
    say("p", ev("cast_command", { targetDeviceId: "none", command: "x" })), say("p", ev("cast_command", { command: "x" })), say("p", ev("cast_command")), say("p", ev("cast_command", null)), say("p", ev("cast_command", { targetDeviceId: 5 })),
    say("tv", ev("cast_command", { targetDeviceId: "tv", command: "self", payload: 1 })), say("p", device("p", "")), say("p", ev("cast_command", { targetDeviceId: "tv", command: "x", payload: 1 })),
  ] },
  { name: "signing in again, and as someone else", steps: [
    ...open("s"), say("s", device("s", "S"), join("viewer")), say("s", join("viewer")), ...everything, say("s", join("other")), ...everything, say("s", join("admin")), say("s", ev("get_receivers")), ...everything, say("s", join("off")), ...everything,
    say("s", join("password")), ...everything, say("s", join("viewer")), say("s", ev("get_receivers")), ...everything,
  ] },
  { name: "accounts switched off, no longer or newly an admin's", steps: [
    ...open("desk", "192.0.2.9"), say("desk", join("admin")), say("desk", ev("start_logging", tok("admin")), ev("start_portal_metrics", tok("admin"))), ...open("tv", "192.0.2.10"), say("tv", device("tv", "TV"), join("viewer")), ...open("p"), say("p", join("other")),
    { recheck: true }, { account: { id: 2, role: "user", active: true } }, { recheck: true }, ...everything, say("desk", ev("get_receivers")),
    { account: { id: 3, role: "admin", active: true } }, { recheck: true }, say("p", ev("get_receivers")), ...everything,
    // Its own last lists go to it too in Node; here it is out before the others are told (`off`).
    { account: { id: 1, role: "user", active: false } }, { recheck: true }, ...everything, say("tv", ev("get_receivers"), device("tv", "TV")), say("tv", join("viewer")), say("p", ev("get_active_devices")),
    { account: { id: 1, role: "user", active: true } }, say("tv", join("viewer")), ...everything,
    { account: { id: 1, role: "user", active: true } }, { account: { id: 2, role: "admin", active: true } }, { account: { id: 3, role: "user", active: true } },
  ] },
  { name: "requests that are none", steps: [
    ask("GET", ""), ask("GET", "?EIO=4"), ask("GET", "?EIO=4&transport=websocket"), ask("GET", "?EIO=4&transport=webtransport"), ask("GET", "?EIO=4&transport=constructor"), ask("GET", "?transport=polling"), ask("GET", "?EIO=3&transport=polling"), ask("GET", "?EIO=4&EIO=3&transport=polling"),
    ask("POST", "?EIO=4&transport=polling", undefined, "40"), ask("PUT", "?EIO=4&transport=polling"), ask("OPTIONS", "?EIO=4&transport=polling", { origin: "https://a.example", "access-control-request-method": "POST" }),
    ask("GET", "?EIO=4&transport=polling&sid=unknown"), ask("POST", "?EIO=4&transport=polling&sid=AAAAAAAAAAAAAAAAAAAA", undefined, "40"), ask("GET", "?EIO=4&transport=polling&sid=__proto__"),
    { open: "a" }, ask("GET", "?EIO=3&transport=polling&sid={sid:a}"), ask("GET", "?transport=polling&sid={sid:a}"), ask("GET", "?EIO=4&transport=websocket&sid={sid:a}"), ask("PUT", "?EIO=4&transport=polling&sid={sid:a}"), ask("DELETE", "?EIO=4&transport=polling&sid={sid:a}"),
    ask("OPTIONS", "?EIO=4&transport=polling&sid={sid:a}"), ask("GET", "?EIO=4&transport=polling&sid=%7Bsid%7D"), ask("POST", "?EIO=4&transport=polling&t=abc&b64=1&sid={sid:a}", { "content-type": "text/plain;charset=UTF-8" }, "40"),
    ask("POST", "?EIO=4&transport=polling&sid={sid:a}", { "content-type": "application/octet-stream" }, "3"), ask("GET", "?EIO=4&transport=polling&sid={sid:a}"),
  ] },
  ...([
    ["40{}"], ["40{\"token\":\"x\"}"], ["40null"], ["40[]"], ["40\"x\""], ["40/,"], ["40/admin,"], ["40/admin,{\"a\":1}"], ["40/admin"], ["40", "40"], ["40", "42/admin,[\"get_receivers\"]"], ["40", "41/admin,"], ["40", "44{}"],
    ["42[\"get_receivers\"]"], ["41"], ["43[]"],
    ["40", "42[\"get_receivers\""], ["40", "42{}"], ["40", "42[]"], ["40", "42"], ["40", "42[\"connect\"]"], ["40", "42[\"disconnecting\"]"], ["40", "42[5]"], ["40", "42[null]"], ["40", "42[\"get_receivers\",]"], ["40", "42[\"get_receivers\",01]"], ["40", "42[\"get_receivers\"] x"],
    ["40", "42[\"get_receivers\", {\"a\" : [1.5e3, -0, \"\\u00e9\\ud83d\"]} ]"], ["40", "42[\"get\\u005freceivers\"]"], ["40", "42[\"a\tb\"]"], ["40", "42[\"get_receivers\",{\"a\"}]"], ["40", "42[\"get_receivers\",\"\\x\"]"],
    ["40", "427[\"get_receivers\"]"], ["40", "4212[\"get_receivers\",1]"], ["40", "431[1]"], ["40", "43[]"], ["40", "43{}"], ["40", "41{}"], ["40", "48"], ["40", "4x"], ["40", "4"],
    ["40", "41", "42[\"get_receivers\"]"], ["40", "41", "40", "42[\"get_receivers\"]"], ["40", "41", "41"],
    ["40", "1"], ["40", "1x"], ["40", ""], ["40", "9"], ["40", "x"], ["40", "b"], ["40", "bAAAA"], ["40", "2"], ["40", "2probe"], ["40", "3"], ["40", "3x"], ["40", "0"], ["40", "5"], ["40", "6"],
    ["40", `3${SEP}6${SEP}42["get_receivers"]${SEP}42["get_active_devices"]${SEP}3`], ["40", `${SEP}42["get_receivers"]`],
  ] as string[][]).flatMap((bodies) => [
    { name: `packets: ${bodies.map((b) => js(b)).join(" then ")}`, steps: [{ open: "a" }, ...bodies.map((b): Step => ({ post: "a", bodies: [b] })), { post: "a", bodies: ["3"] }] as Step[] },
  ]),
  ...["1", "9", "2", "41", "42{}", "42[\"get_receivers\"]", "3"].map((body) => (
    { name: `a GET waits: ${js(body)}`, steps: [...open("a"), { wait: "a" }, { post: "a", bodies: [body] }, { post: "a", bodies: ["3"] }] as Step[] })),
  { name: "a GET waits: a second one", steps: [...open("a"), { wait: "a" }, ask("GET", "?EIO=4&transport=polling&sid={sid:a}"), { post: "a", bodies: ["3"] }] },
  { name: "a GET waits: told by someone else", steps: [...open("a"), say("a", join("viewer")), { wait: "a" }, ...open("b"), say("b", device("b", "B"), join("other")), { wait: "a" }, say("b", "1"), say("a", "41"), say("a", "1")] },
];

const CORS: { name: string; steps: Step[] }[] = [
  { name: "origins", steps: [
    ...["https://a.example", "https://b.example", "https://evil.example", "*", "null", "https://A.example"].flatMap((origin) => [
      ask("OPTIONS", "?EIO=4&transport=polling", { origin, "access-control-request-method": "POST", "access-control-request-headers": "content-type" }), ask("GET", "?EIO=4&transport=polling&sid=unknown", { origin }),
    ]),
    ask("OPTIONS", "?EIO=4&transport=polling&sid=unknown", { origin: "https://a.example" }), ask("OPTIONS", ""), ask("GET", "?EIO=4&transport=none"),
    { open: "a" }, ask("POST", "?EIO=4&transport=polling&sid={sid:a}", { origin: "https://a.example" }, "40"), ask("PUT", "?EIO=4&transport=polling&sid={sid:a}", { origin: "https://b.example" }),
  ] },
];
const ORIGINS = ["https://a.example", "https://b.example", "*"];

async function main() {
  const { initDB, sequelize } = (await import("../../../src/db")) as any;
  const { loadSettings, saveSetting } = await import("../../../src/config/settings");
  const { User } = await import("../../../src/models/User");
  const { createJWT } = await import("../../../src/auth/jwt");
  const { forgetAccountStatus } = await import("../../../src/auth/accountStatus");
  const { SocketService } = await import("../../../src/services/SocketService");
  const { setLogBroadcaster } = await import("../../../src/infra/logger");
  await initDB();
  await loadSettings();
  const setAccounts = async () => {
    for (const a of ACCOUNTS) await User.upsert({ id: a.id, email: `${a.id}@example.com`, name: `U${a.id}`, role: a.role, isActive: a.active } as any);
    for (const a of ACCOUNTS) forgetAccountStatus(a.id);
  };
  await setAccounts();
  const real = Object.fromEntries(Object.entries(TOKENS).map(([who, t]) => [who, createJWT(t.fields as any, t.expiresIn)]));
  const withTokens = (text: string) => text.replace(/\{token:(\w+)\}/g, (_, who) => real[who]);

  /** One server, as server.ts makes it, but for the transports. */
  const start = async () => {
    const server = http.createServer((_req, res) => { res.statusCode = 404; res.end(); });
    const service = new SocketService();
    service.init(server);
    setLogBroadcaster(() => {}); // only the log lines the cases send
    const engine = (service as any).io.engine;
    engine.opts.transports = ["polling"]; // what Rust serves
    await new Promise<void>((r) => server.listen(0, "127.0.0.1", () => r()));
    return { server, service, engine, port: (server.address() as any).port as number };
  };
  type Running = Awaited<ReturnType<typeof start>>;

  /** Names for ids, in the order they turn up. */
  class Names {
    sids = new Map<string, string>();
    ids = new Map<string, string>();
    add(kind: "sid" | "socket", who: string, id: string) {
      let label = who;
      for (let n = 2; [...this.ids.values()].includes(`{${kind}:${label}}`); n++) label = `${who}${n}`;
      this.ids.set(id, `{${kind}:${label}}`);
      if (kind === "sid") this.sids.set(who, id);
    }
    hide(text: string) {
      for (const [id, label] of this.ids) text = text.replaceAll(id, label);
      for (const [who, token] of Object.entries(real)) text = text.replaceAll(token, `{token:${who}}`);
      return text;
    }
    fill(text: string) { return text.replace(/\{sid:(\w+)\}/g, (_, who) => this.sids.get(who) ?? "unknown"); }
  }
  const learn = (names: Names, who: string, heard: string) => {
    for (const packet of heard.split(SEP)) {
      const found = /^40\{"sid":"([^"]+)"\}$/.exec(packet);
      if (found) names.add("socket", who, found[1]);
    }
  };

  const request = (run: Running, method: string, query: string, headers: Record<string, string> = {}, body?: string) =>
    new Promise<{ status: number; body: string; headers: Record<string, string> }>((resolve) => {
      const req = http.request({ host: "127.0.0.1", port: run.port, method, path: `/socket.io/${query}`, agent: false, headers: { ...headers, ...(body === undefined ? {} : { "content-length": String(Buffer.byteLength(body)) }) } }, (res) => {
        const chunks: Buffer[] = [];
        res.on("data", (c) => chunks.push(c));
        res.on("end", () => {
          const shown: Record<string, string> = {};
          for (const [name, value] of Object.entries(res.headers)) if (!["date", "connection", "transfer-encoding", "keep-alive"].includes(name)) shown[name] = String(value);
          resolve({ status: res.statusCode!, body: Buffer.concat(chunks).toString("utf8"), headers: shown });
        });
      });
      req.on("error", () => resolve({ status: 0, body: "", headers: {} }));
      req.end(body);
    });

  const play = async (run: Running, steps: Step[]) => {
    const names = new Names();
    const waiting = new Map<string, { done?: { status: number; body: string } }>();
    const told: any[] = [];
    const q = (who: string) => `?EIO=4&transport=polling&sid=${names.sids.get(who)}`;
    for (const step of steps) {
      const out: any = { ...step };
      if ("open" in step) {
        const peer = step.peer ?? `198.51.100.${names.sids.size + 1}`;
        out.peer = peer;
        const said = await request(run, "GET", "?EIO=4&transport=polling", { "x-portalcast-front": FRONT, "x-portalcast-peer": peer });
        names.add("sid", step.open, JSON.parse(said.body.slice(1)).sid);
        Object.assign(out, { status: said.status, says: names.hide(said.body), headers: said.headers });
      } else if ("post" in step) {
        out.said = [];
        for (const body of step.bodies) {
          const said = await request(run, "POST", q(step.post), { "content-type": "text/plain;charset=UTF-8" }, withTokens(body));
          out.said.push([said.status, said.body]);
        }
      } else if ("wait" in step) {
        const held: { done?: { status: number; body: string } } = {};
        waiting.set(step.wait, held);
        void request(run, "GET", q(step.wait)).then((said) => { held.done = said; });
      } else if ("ask" in step) {
        const said = await request(run, step.ask.method, names.fill(step.ask.query), step.ask.headers, step.ask.body);
        if (said.body.startsWith("40{")) learn(names, "a", said.body);
        Object.assign(out, { status: said.status, says: names.hide(said.body), headers: said.headers });
      } else if ("push" in step) {
        const { event, data } = step.push as any;
        const now = Date.now;
        Date.now = () => NOW;
        if (event === "config_changed") run.service.broadcastConfigChange(data.hash);
        else if (event === "preferences_changed") run.service.broadcastPreferencesChanged(Number(step.push.room.slice(5)), data.preferences);
        else if (event === "server_log") run.service.broadcastLog(data.level, data.message, data.timestamp);
        else run.service.broadcastPortalRequest(data);
        Date.now = now;
      } else if ("account" in step) {
        await User.update({ role: step.account.role, isActive: step.account.active } as any, { where: { id: step.account.id } });
        forgetAccountStatus(step.account.id);
      } else {
        await run.service.recheck();
      }
      await sleep(25);
      const heard: Record<string, string> = {};
      for (const [who, sid] of names.sids) {
        const held = waiting.get(who);
        if (held) {
          if (!held.done) continue;
          waiting.delete(who);
          learn(names, who, held.done.body);
          heard[who] = held.done.body;
        }
        if (run.engine.clients[sid]?.writeBuffer.length) {
          const more = (await request(run, "GET", q(who))).body;
          learn(names, who, more);
          heard[who] = heard[who] === undefined ? more : `${heard[who]}${SEP}${more}`;
        }
      }
      out.heard = Object.fromEntries(Object.entries(heard).map(([who, text]) => [who, names.hide(text)]));
      out.alive = [...names.sids].filter(([, sid]) => run.engine.clients[sid]).map(([who]) => who);
      const closing = out.alive.filter((who: string) => run.engine.clients[names.sids.get(who)!].readyState !== "open");
      if (closing.length) out.closing = closing;
      told.push(out);
    }
    for (const sid of names.sids.values()) run.engine.clients[sid]?.close(true);
    await sleep(5);
    return told;
  };

  /** The web app's own client: what it posts, and what its GETs are answered with. */
  const realClient = async (run: Running) => {
    const { io } = createRequire(path.join(here, "../../../../portalcast-webui/package.json"))("socket.io-client");
    const names = new Names();
    const [posts, heard]: [any[], string[]] = [[], []];
    const refused: string[] = [];
    const watch = (req: http.IncomingMessage, res: http.ServerResponse) => {
      const isNew = !/[?&]sid=/.test(req.url!);
      let body = "";
      if (req.method === "POST") req.on("data", (c) => { body += c; });
      const end = res.end.bind(res) as any;
      (res as any).end = (text: any, ...rest: any[]) => {
        const said = String(text ?? "");
        if (res.statusCode !== 200) refused.push(`${res.statusCode} ${said}`);
        else if (req.method === "POST") posts.push([body, res.statusCode, said]);
        else if (isNew) names.add("sid", "web", JSON.parse(said.slice(1)).sid);
        else { learn(names, "web", said); heard.push(said); }
        return end(text, ...rest);
      };
    };
    run.server.prependListener("request", watch);
    const steps: any[] = [];
    const take = () => {
      if (!posts.length && !heard.length) return;
      const [sent, got] = [posts.splice(0), heard.splice(0)];
      steps.push({ post: "web", bodies: sent.map(([b]) => names.hide(b)), said: sent.map(([, status, says]) => [status, says]), heard: got.length ? { web: names.hide(got.join(SEP)) } : {}, alive: ["web"] });
    };
    const socket = io(`http://127.0.0.1:${run.port}`, { transports: ["polling", "websocket"], reconnection: true, extraHeaders: { "x-portalcast-front": FRONT, "x-portalcast-peer": "198.51.100.1" } });
    const got: unknown[] = [];
    for (const event of ["receivers_list", "receivers_updated", "active_devices_list", "active_devices_updated", "active_user_count", "receive_cast_command", "config_changed", "preferences_changed"]) socket.on(event, (data: unknown) => got.push([event, data]));
    await new Promise<void>((resolve, reject) => { socket.once("connect", () => resolve()); socket.once("connect_error", reject); });
    await sleep(60);
    take();
    const act = async (f: () => void) => { f(); await sleep(80); take(); };
    await act(() => { socket.emit("register", { id: "web-1", name: "TV (web-)", type: "receiver" }); socket.emit("get_receivers"); socket.emit("get_active_devices"); });
    await act(() => { socket.emit("register", { id: "web-1", name: "Mara (web-)", type: "receiver" }); socket.emit("join_user_room", { token: real.viewer }); });
    await act(() => socket.emit("get_receivers"));
    await act(() => socket.emit("cast_command", { targetDeviceId: "web-1", command: "play", payload: { id: "5", title: "Zoë \ud83d\ude00", playbackInfo: undefined } }));
    assert.deepEqual(got.at(-1), ["receive_cast_command", { command: "play", payload: { id: "5", title: "Zoë \ud83d\ude00" }, from: "Mara (web-)" }]);
    // The server forgets the session (a restart): the client is refused and comes back by itself.
    const before = names.sids.get("web")!;
    delete run.engine.clients[before];
    const back = new Promise<void>((resolve) => socket.once("connect", () => resolve()));
    socket.emit("get_receivers");
    await back;
    await sleep(60);
    // Once or twice: its GET and its POST may both be under way.
    assert.deepEqual([...new Set(refused)], ['400 {"code":1,"message":"Session ID unknown"}']);
    assert.notEqual(names.sids.get("web"), before);
    posts.length = heard.length = 0;
    const left = names.sids.get("web")!;
    socket.disconnect();
    await sleep(60);
    const goodbye = posts.map(([b]) => b);
    assert.equal(run.engine.clients[left], undefined);
    run.server.removeListener("request", watch);
    return { steps, refused: refused.slice(0, 1), goodbye };
  };

  const plain = await start();
  const cases: any[] = [];
  for (const c of CASES) {
    cases.push({ name: c.name, origins: [], steps: await play(plain, c.steps) });
    await setAccounts();
  }
  const client = await realClient(plain);
  cases.push({ name: "the real client", origins: [], steps: [{ open: "web", peer: "198.51.100.1", heard: {}, alive: ["web"] }, ...client.steps, { post: "web", bodies: client.goodbye, said: client.goodbye.map(() => [200, "ok"]), heard: {}, alive: [] }], refused: client.refused });
  await saveSetting("allowedOrigins", ORIGINS);
  const listed = await start();
  for (const c of CORS) cases.push({ name: c.name, origins: ORIGINS, steps: await play(listed, c.steps) });

  const text = JSON.stringify({ now: NOW, accounts: ACCOUNTS, tokens: TOKENS, cases }).replaceAll('{"name":', '\n{"name":') + "\n";
  for (const token of Object.values(real)) assert.ok(!text.includes(token));
  fs.writeFileSync(path.join(here, "sockets.json"), text);
  console.log(`${cases.length} cases, ${cases.reduce((n, c) => n + c.steps.length, 0)} steps, ${text.length} bytes`);
  await sequelize?.close?.();
  fs.rmSync(DATA, { recursive: true, force: true });
  process.exit(0);
}
main().catch((err) => { console.error(err); process.exit(1); });
