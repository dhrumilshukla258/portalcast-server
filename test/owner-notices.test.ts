// What only the owner can do, with the settings of the owner's server: Rust asks the provider and runs the nightly jobs,
// Node answers Admin's overview, enriches and probes the portal's health. The front door is a stand-in; nothing is asked of
// TMDB or OMDb.
import { test, before, after } from "node:test";
import assert from "node:assert/strict";
import crypto from "node:crypto";
import http from "node:http";
import type { AddressInfo } from "node:net";
import axios from "axios";

const NOTICES = [{ id: "disk", what: "The disk is nearly full", toDo: "Make room on it.", since: "2026-12-23T10:00:00.000Z" }];
const told: any[] = [];
let isAway = false;
let isGone = false;
const frontDoor = http.createServer((req, res) => {
  if (isGone) return void req.socket.destroy();
  let text = "";
  req.on("data", (c) => (text += c));
  req.on("end", () => {
    const answers: Record<string, unknown> = {
      "GET /notices": NOTICES,
      "GET /jobs/list": { items: [], integrity: null },
      "POST /provider/ask": { ok: { portals: [], signIn: null, hasNoLocks: false }, slot: 0 },
    };
    const asked = `${req.method} ${req.url}`;
    if (isAway && asked.includes("/notices")) return res.writeHead(500).end();
    if (asked === "POST /notices/told") { told.push(JSON.parse(text)); return res.writeHead(204).end(); }
    res.writeHead(200, { "content-type": "application/json" }).end(JSON.stringify(answers[asked] ?? {}));
  });
});
const realGet = axios.get;

before(async () => {
  await new Promise<void>((resolve) => frontDoor.listen(0, "127.0.0.1", resolve));
  process.env.PORTALCAST_FRONT_TOKEN = crypto.randomBytes(32).toString("hex");
  process.env.PORTALCAST_CONTROL_PORT = String((frontDoor.address() as AddressInfo).port);
  delete process.env.PORTALCAST_CONTROL_SOCKET;
  process.env.PORTALCAST_PROVIDER = "rust";
  process.env.PORTALCAST_JOBS = "rust";
  process.env.RUST_LEAVE = "settings,users,content,downloads";
  delete process.env.PORTALCAST_M3U;
  delete process.env.PORTALCAST_FIGURES;
  const { initDB } = await import("../src/db");
  await initDB();
  const { loadSettings } = await import("../src/config/settings");
  await loadSettings();
});
after(() => { axios.get = realGet; frontDoor.closeAllConnections(); frontDoor.close(); });

/** The last thing the front door was told, once it is as wanted. */
async function saidUntil(isIt: (said: any) => boolean): Promise<any> {
  for (let i = 0; i < 200; i++) {
    const last = told.at(-1);
    if (last && isIt(last)) return last;
    await new Promise((resolve) => setTimeout(resolve, 10));
  }
  throw new Error(`not told: ${JSON.stringify(told)}`);
}

test("the overview Node answers has the front door's notices, and comes without them when it does not answer", async () => {
  const { overviewRoutes } = await import("../src/routes/admin/overview");
  const { createJWT } = await import("../src/auth/jwt");
  const headers = { authorization: `Bearer ${createJWT({ role: "admin" }, 3600)}` };
  const h: any = { response: (body: any) => ({ code: (status: number) => ({ body, status }) }) };
  const overview = async () => JSON.parse(JSON.stringify(await (overviewRoutes[0].handler as any)({ headers }, h)));
  assert.deepEqual((await overview()).needs.notices, NOTICES);
  isAway = true;
  const without = await overview();
  isAway = false;
  assert.equal(without.status, undefined, "the page itself is there");
  assert.equal("notices" in without.needs, false);
  assert.equal(without.needs.pendingUsers, 0);
});

test("a key that is refused to Node is told, and that it is accepted again", async () => {
  const { saveSetting } = await import("../src/config/settings");
  const { fetchTvSeasonAsked } = await import("../src/content/tmdb");
  const key = crypto.randomBytes(8).toString("hex");
  await saveSetting("tmdbToken", key);
  const answers = (status: number) => {
    (axios as any).get = async () => {
      if (status === 200) return { data: { episodes: [] } };
      throw Object.assign(new Error(`status ${status}`), { response: { status } });
    };
  };
  answers(401);
  await fetchTvSeasonAsked(1, 1);
  const refused = [{ site: "tmdb", key }];
  assert.deepEqual((await saidUntil((said) => said.keys.length > 0)).keys, refused);
  // Too many questions say nothing of the key.
  answers(429);
  await fetchTvSeasonAsked(1, 1);
  assert.deepEqual(told.at(-1).keys, refused);
  answers(200);
  await fetchTvSeasonAsked(1, 1);
  await saidUntil((said) => said.keys.length === 0);
});

test("a provider that is away is told, and what could not be said is said with the next", async () => {
  const { providerIsMissing } = await import("../src/services/portalHealth");
  const { noteJob, noteKey } = await import("../src/services/ownerNotices");
  isAway = true;
  const before = Date.now();
  providerIsMissing(true);
  await new Promise((resolve) => setTimeout(resolve, 100));
  isAway = false;
  noteKey("omdb", "x", true);
  const said = await saidUntil((s) => s.keys.length > 0);
  assert.ok(said.awaySince >= before, JSON.stringify(said));
  // A job of Node's own is nobody's matter but Admin's list.
  noteJob("sports", "it failed");
  noteJob("backup", "not enough room");
  assert.deepEqual((await saidUntil((s) => s.jobs.backup)).jobs, { backup: "not enough room" });
});

test("what a provider wrote is cut, and a message that is refused is not said again and again", async () => {
  const { noteKey, noteProvider } = await import("../src/services/ownerNotices");
  noteProvider({ ends: "9".repeat(70_000), status: { odd: 1 } });
  const { provider } = await saidUntil((s) => s.provider.ends);
  assert.deepEqual(provider, { ends: "9".repeat(100) });

  const waits: unknown[] = [];
  const real = globalThis.setTimeout;
  (globalThis as any).setTimeout = (f: () => void, ms?: number) => { waits.push(ms); return real(f, ms); };
  try {
    isAway = true;
    noteKey("omdb", "refused message", true);
    await new Promise((resolve) => real(resolve, 200));
    assert.ok(!waits.includes(10_000), "it was answered: not again by itself");
    isAway = false;
    noteKey("omdb", "the next change", true);
    const { keys } = await saidUntil((s) => s.keys.some((k: any) => k.key === "the next change"));
    assert.ok(keys.some((k: any) => k.key === "refused message"), "nothing is lost by it");
    // Nobody there: that is tried again.
    isGone = true;
    noteKey("omdb", "nobody there", true);
    await new Promise((resolve) => real(resolve, 200));
    assert.ok(waits.includes(10_000));
  } finally {
    isGone = false;
    globalThis.setTimeout = real;
  }
});

test("a brake says how often the account was refused in a row", async () => {
  const { SignInBrake } = await import("../src/providers/signInBrake");
  const seen: object[] = [];
  const brake = new SignInBrake(undefined, (said) => seen.push(said));
  brake.failed("away", "no connection");
  brake.failed("refused", "401");
  brake.failed("blocked", "blocked");
  brake.reset();
  assert.deepEqual(seen, [
    { refusals: undefined, isBlocked: undefined },
    { refusals: 1, isBlocked: undefined },
    { refusals: 2, isBlocked: true },
    { refusals: undefined, isBlocked: undefined },
  ]);
});
