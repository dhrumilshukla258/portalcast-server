// Writes rust/tests/cases/stream-tokens.json: what services/StreamTokens.ts does with stream tokens, step
// by step on a fake clock (made, reused, inherited, resolved from several networks, ended by age,
// swept), the security events each refusal makes and when they ban. Tokens are random, so the file
// names them: "$film$" stands for the token called film.
//
// The same steps then run in a second process where the tokens have an owner (infra/streamTokenOwner.ts
// with a small stand-in for rust/src/stream_tokens.rs) and must come out the same, and what happens
// when the owner cannot be reached is checked. A third process checks the header, the question and
// the stream reports through hapi, with the control socket's calls answered in memory.
// Run: npx tsx rust/tests/cases/gen-stream-tokens.ts
import assert from "node:assert/strict";
import { execFileSync } from "node:child_process";
import crypto from "node:crypto";
import { EventEmitter } from "node:events";
import fs from "node:fs";
import http from "node:http";
import os from "node:os";
import path from "node:path";
import v8 from "node:v8";
import vm from "node:vm";

const MODE = process.argv[2] ?? "alone";
const FRONT = crypto.randomBytes(32).toString("hex");
process.env.JWT_SECRET ??= crypto.randomBytes(32).toString("hex");
process.env.SQLITE_DB_PATH ??= fs.mkdtempSync(path.join(os.tmpdir(), "pc-gen-stream-tokens-"));
if (MODE === "door") {
  process.env.PORTALCAST_FRONT_TOKEN = FRONT;
  process.env.PORTALCAST_CONTROL_PORT = "1";
}
const here = path.dirname(new URL(import.meta.url).pathname.replace(/^\/([A-Za-z]:)/, "$1"));
const self = path.join(here, "gen-stream-tokens.ts");

const MIN = 60_000, HOUR = 60 * MIN;
const START = Date.parse("2026-12-22T12:00:00Z");
const realNow = Date.now;
let now = START;
if (MODE !== "door") Date.now = () => now;

let T: typeof import("@/services/StreamTokens");
let createTokenShare: typeof import("@/infra/streamTokenOwner").createTokenShare;
let registerStreamTokens: typeof import("@/infra/streamTokenOwner").registerStreamTokens;
let security: typeof import("@/services/SecurityEvents");
/** After the environment above is set. */
async function load() {
  T = await import("@/services/StreamTokens");
  ({ createTokenShare, registerStreamTokens } = await import("@/infra/streamTokenOwner"));
  security = await import("@/services/SecurityEvents");
  const { SecurityEvent } = await import("@/models/SecurityEvent");
  (SecurityEvent as any).bulkCreate = async (rows: any[]) => { written.push(...rows); return []; };
}

// Security events are written 2 s later: that timer runs when `events()` asks.
const realTimeout = globalThis.setTimeout;
let flushes: (() => void)[] = [];
let written: any[] = [];
function events(run: () => void): any[] {
  written = []; flushes = [];
  (globalThis as any).setTimeout = (fn: () => void, ms: number, ...rest: any[]) => (ms === 2000 ? (flushes.push(fn), { unref() {} }) : realTimeout(fn, ms, ...rest));
  try { run(); } finally { globalThis.setTimeout = realTimeout; }
  for (const f of flushes) f();
  return written.map((e) => ({ kind: e.kind, ip: e.ip, path: e.path, detail: e.detail }));
}

/** Without what Node reads as absent, so both sides compare as they are used. */
const plain = (v: any): any => JSON.parse(JSON.stringify(v, (k, x) => (x === null && k !== "" ? undefined : (k === "brief" || k === "stable") && x === false ? undefined : x)));

// ---- the owner's stand-in: the rules of rust/src/stream_tokens.rs in a few lines -----------------
function standIn() {
  const held = new Map<string, any>(), gone = new Set<string>(), stable = new Map<string, { token: string; at: number }>();
  const over = (e: any) => now - e.lastSeen > (e.brief ? 30 * MIN : 6 * HOUR);
  const home = (ip: string) => /^(10\.|192\.168\.|127\.|172\.(1[6-9]|2\d|3[01])\.|fd|fc|fe80|::1$)/.test(ip);
  const key = (e: any) => [e.resource, e.userLabel, e.part ?? "", e.variant ?? ""].join("\0");
  const state = { down: false, old: false, calls: [] as { path: string; bytes: number }[] };
  function resolve(id: string, from: string): any {
    const ip = from.replace(/^::ffff:/, ""); // Security::client_ip
    const e = held.get(id);
    if (!e) return { id, is: gone.has(id) ? "ended" : "unknown" };
    if (over(e)) { held.delete(id); gone.add(id); return { id, is: "ended" }; }
    e.lastSeen = now;
    if (ip && ip !== "unknown") {
      e.firstIp ??= ip;
      if (e.firstIp !== ip && !(home(e.firstIp) && home(ip))) return { id, is: "wrong", kind: e.kind ?? null };
    }
    return { id, is: "found", entry: { ...e } };
  }
  async function call(_method: string, where: string, body?: any): Promise<any> {
    const text = JSON.stringify(body);
    state.calls.push({ path: where, bytes: text.length });
    if (state.old) throw new Error(`front door POST ${where}: 404`);
    if (state.down) throw new Error("connect ECONNREFUSED");
    const m = JSON.parse(text);
    if (where === "/tokens/resolve") return resolve(m.token, m.ip);
    const refused: string[] = [], missing: string[] = [];
    for (const { id, ...e } of m.tokens) {
      if (typeof e.resource !== "string" || (e.label != null && typeof e.label !== "string")) { refused.push(id); continue; }
      const was = held.get(id);
      if (was) { was.lastSeen = Math.max(was.lastSeen, e.lastSeen); was.firstIp ??= e.firstIp; }
      else held.set(id, plain(e));
      if (e.stable) stable.set(key(e), { token: id, at: e.lastSeen });
    }
    for (const [id, at] of Object.entries<number>(m.seen)) {
      const e = held.get(id);
      if (!e) { missing.push(id); continue; }
      e.lastSeen = Math.max(e.lastSeen, at);
      if (e.stable) stable.set(key(e), { token: id, at });
    }
    return { refused, missing };
  }
  const sweep = () => {
    for (const [id, e] of held) if (over(e)) { held.delete(id); gone.add(id); }
    for (const [k, s] of stable) if (now - s.at > 6 * HOUR || !held.has(s.token)) stable.delete(k);
    return { tokens: held.size, ended: gone.size, stable: stable.size };
  };
  return { held, state, call, resolve, sweep };
}

const request = (id: string | undefined, ip: string, forwarded?: string): any => ({
  app: {}, method: "get", path: "/api/proxy/stream", query: id === undefined ? {} : { t: id },
  headers: forwarded ? { "x-forwarded-for": forwarded } : {}, info: { remoteAddress: ip },
});

// ---- the steps ----------------------------------------------------------------------------------
async function steps(owner: ReturnType<typeof standIn> | null) {
  const share = owner ? createTokenShare(owner.call as any, false) : null;
  if (share) { T.setTokenOwner(share); await share.send(); }
  const out: any[] = [];
  const names = new Map<string, string>(); // name -> token
  const called = new Map<string, string>(); // token -> name
  const base = { ended: T.streamTokenCounts().ended };
  const named = (v: any) => {
    let s = JSON.stringify(plain(v));
    for (const [token, name] of called) s = s.replaceAll(token, `$${name}$`);
    return JSON.parse(s);
  };
  /** Owner: what waits goes over, and what it has is let go here, as a minute later. */
  const handOver = async () => {
    if (!share) return;
    await share.send();
    const was = now;
    now += 61_000;
    try { share.letGo(); } finally { now = was; }
  };
  const entryOf = (token: string) => (owner ? owner.held.get(token) : T.heldToken(token));

  const after = (ms: number) => { now += ms; };
  async function mint(name: string, resource: string, user: string, o: { referer?: string; meta?: any; reuse?: boolean } = {}) {
    const make = o.reuse ? T.mintOrReuseStreamToken : T.mintStreamToken;
    const token = make(resource, user, o.referer, o.meta);
    if (called.has(token)) name = called.get(token)!;
    else {
      assert.ok(!names.has(name), `${name} twice`);
      names.set(name, token); called.set(token, name);
    }
    await handOver();
    if (owner) assert.equal(T.heldToken(token), undefined, "let go");
    out.push({ now, op: "mint", token: name, reuse: Boolean(o.reuse), resource, user, ...(o.referer ? { referer: o.referer } : {}), meta: named(o.meta ?? {}), entry: named(entryOf(token)) });
    return name;
  }
  function child(of: string) {
    const meta = T.inheritTokenMeta(entryOf(names.get(of)!) as any);
    out.push({ now, op: "child", of, meta: named(meta) });
    return meta;
  }
  function use(name: string | null, ip: string) {
    const token = name === null ? crypto.randomBytes(16).toString("hex") : names.get(name)!;
    const r = request(token, ip);
    let entry: any = null, is = "found";
    const seen = events(() => {
      if (share && owner) share.read(r, Buffer.from(JSON.stringify(owner.resolve(token, ip)), "utf8").toString("latin1"));
      entry = T.streamTokenFromRequest(r);
      // As the routes do (proxy.ts, live.ts).
      if (!entry && r.query.t && !r.app.streamTokenKnown) security.recordFromRequest(r, "stream_token_invalid");
    });
    if (!entry) is = !r.app.streamTokenKnown ? "unknown" : seen.length ? "wrong" : "ended";
    out.push({ now, op: "resolve", token: name, ip, is, ...(entry ? { entry: named(entry) } : {}), events: seen });
    return is;
  }
  function sweep() {
    T.sweepStreamTokens();
    const c = T.streamTokenCounts();
    const counts = owner ? owner.sweep() : { tokens: c.held, ended: c.ended - base.ended, stable: c.stable };
    out.push({ now, op: "sweep", counts });
  }

  const TV = "192.168.1.20", CAST = "192.168.1.21", DOCKER = "172.18.0.4", PHONE = "203.0.113.9", CAFE = "198.51.100.7", V6 = "2001:db8::7", ULA = "fd12::5";
  const film = {
    kind: "movie", label: "Ça ira ✓ \"1\"", category: "Films", itemType: "movie", itemId: "movie_7", profileId: 2, hideable: true,
    resolve: { id: "7", series: "", cmd: "/media/7.mpg" },
  };

  // Made: every field, none, and what the explicit arguments win over.
  await mint("film", "http://cdn.invalid/film/index.m3u8?u=1", "ann@example.invalid", { referer: "http://portal.invalid/", meta: film });
  await mint("bare", "ffrt http://portal.invalid/ch/1", "user:2");
  await mint("film2", "http://cdn.invalid/film/index.m3u8?u=1", "ann@example.invalid", { meta: film }); // never reused
  await mint("clobber", "http://cdn.invalid/right", "ann@example.invalid", { meta: { resource: "http://cdn.invalid/wrong", userLabel: "x", label: "L", createdAt: 1, lastSeen: 1 } as any });
  await mint("noItem", "http://cdn.invalid/x", "ann@example.invalid", { meta: { kind: "movie", label: "Only a name", itemId: "" } });
  await mint("given", "http://cdn.invalid/y", "ann@example.invalid", { meta: { itemType: "episode", itemId: "9", attemptId: "older" } });
  await mint("attemptOnly", "http://cdn.invalid/z", "ann@example.invalid", { meta: { attemptId: "alone" } });
  await mint("nulls", "http://cdn.invalid/n", "ann@example.invalid", { meta: { kind: "live", label: null, category: undefined, profileId: null } as any });
  await mint("channel", "http://portal.invalid/ch/5", "bob@example.invalid", { meta: { kind: "live", label: "Five", category: "News", itemType: "live", itemId: "5", resolve: { cmd: "http://portal.invalid/ch/5" } } });
  await mint("local", "local:12", "bob@example.invalid", { meta: { kind: "series", label: "S1E1", category: "Library", itemType: "episode", itemId: "LF12", hideable: false } });
  await mint("download", JSON.stringify({ id: "7", isSeries: false, title: "Ça" }), "bob@example.invalid", { meta: { kind: "movie", label: "Ça" } });

  // Inherited: never the resource, the part or the variant; the attempt is the first token's.
  const filmMeta = child("film");
  child("bare"); child("noItem"); child("given"); child("channel");
  await mint("segment", "http://cdn.invalid/film/1.ts", "ann@example.invalid", { referer: "http://portal.invalid/", meta: filmMeta });
  const second = child("segment");
  await mint("key", "http://cdn.invalid/film/key", "ann@example.invalid", { meta: { ...second, part: "key", brief: false } });
  child("key");
  assert.ok(!("part" in plain(second)));

  // Reused: by resource, viewer, part and variant; not by referer or details.
  const live = { kind: "live", label: "Five", itemType: "live", itemId: "5", attemptId: "a5" };
  await mint("s1", "ch5<_>1", "bob@example.invalid", { reuse: true, meta: live });
  after(4000);
  await mint("s1b", "ch5<_>1", "bob@example.invalid", { reuse: true, meta: live });
  await mint("s1c", "ch5<_>1", "bob@example.invalid", { reuse: true, referer: "http://other.invalid/", meta: { ...live, label: "Another name", category: "New" } });
  await mint("s1ann", "ch5<_>1", "ann@example.invalid", { reuse: true, meta: live });
  await mint("s2", "ch5<_>2", "bob@example.invalid", { reuse: true, meta: live });
  await mint("s2audio", "ch5<_>2<_>audio.m3u8", "bob@example.invalid", { reuse: true, meta: live });
  await mint("vHd", "ch5", "bob@example.invalid", { reuse: true, meta: { variant: "hd/index.m3u8?t=1" } });
  await mint("vSd", "ch5", "bob@example.invalid", { reuse: true, meta: { variant: "sd/index.m3u8?t=1" } });
  await mint("vNone", "ch5", "bob@example.invalid", { reuse: true });
  await mint("vEmpty", "ch5", "bob@example.invalid", { reuse: true, meta: { variant: "" } });
  await mint("vHd2", "ch5", "bob@example.invalid", { reuse: true, meta: { variant: "hd/index.m3u8?t=1" } });
  await mint("pKey", "http://cdn.invalid/k", "bob@example.invalid", { reuse: true, meta: { ...live, part: "key", brief: true } });
  await mint("pFile", "http://cdn.invalid/k", "bob@example.invalid", { reuse: true, meta: { ...live, part: "file", brief: true } });
  await mint("pList", "http://cdn.invalid/k", "bob@example.invalid", { reuse: true, meta: { ...live, part: "playlist", brief: true } });
  await mint("pKey2", "http://cdn.invalid/k", "bob@example.invalid", { reuse: true, meta: { ...live, part: "key", brief: true } });
  await mint("notReused", "ch5<_>1", "bob@example.invalid", { meta: live }); // mintStreamToken
  await mint("s1d", "ch5<_>1", "bob@example.invalid", { reuse: true, meta: live });

  // From the same network and from others.
  after(1000);
  assert.equal(use("film", TV), "found");
  use("film", TV); use("film", CAST); use("film", DOCKER); use("film", ULA); use("film", "::1"); use("film", `::ffff:${CAST}`);
  assert.equal(use("film", PHONE), "wrong");
  use("film", V6); use("film", TV);
  use("bare", PHONE); use("bare", PHONE); use("bare", CAFE); use("bare", TV); use("bare", V6); use("bare", `::ffff:${PHONE}`);
  use("channel", V6); use("channel", V6); use("channel", "2001:db8::8"); use("channel", TV);
  use("local", "unknown"); use("local", CAFE); use("local", PHONE); use("local", "unknown"); use("local", CAFE);
  use("download", ""); use("download", TV);
  use(null, PHONE); use(null, TV); use(null, "unknown");
  // The attempt's network is not inherited: each link has its own.
  use("segment", CAFE); use("segment", TV); use("key", TV);
  // A link minted again after it was used keeps its network.
  use("s1", PHONE);
  await mint("s1e", "ch5<_>1", "bob@example.invalid", { reuse: true, meta: live });
  use("s1", CAFE); use("s1", PHONE);

  // Ended by age: 30 minutes for a live playlist's parts, 6 hours for the others, since the last use.
  use("pKey", TV); use("pFile", TV);
  after(30 * MIN);
  assert.equal(use("pKey", TV), "found"); // exactly 30 minutes
  after(1);
  assert.equal(use("pFile", TV), "ended");
  use("pFile", TV); use("pFile", PHONE);
  await mint("pFileAgain", "http://cdn.invalid/k", "bob@example.invalid", { reuse: true, meta: { ...live, part: "file", brief: true } });
  await mint("pListAgain", "http://cdn.invalid/k", "bob@example.invalid", { reuse: true, meta: { ...live, part: "playlist", brief: true } });
  sweep();
  // Kept alive by the playlist only, then by its use only.
  for (let i = 0; i < 4; i++) { after(20 * MIN); await mint("no", "http://cdn.invalid/k", "bob@example.invalid", { reuse: true, meta: { ...live, part: "file", brief: true } }); }
  assert.equal(use("pFileAgain", CAST), "found");
  for (let i = 0; i < 3; i++) { after(25 * MIN); assert.equal(use("pFileAgain", CAST), "found"); }
  await mint("no", "http://cdn.invalid/k", "bob@example.invalid", { reuse: true, meta: { ...live, part: "file", brief: true } });
  sweep();
  // The wrong network is a use too.
  now = START + 6 * HOUR + 4000;
  assert.equal(use("film", PHONE), "wrong");
  after(3 * HOUR);
  assert.equal(use("film", TV), "found");
  use("film2", TV); use("given", PHONE); use("channel", V6);
  sweep();
  await mint("s2late", "ch5<_>2", "bob@example.invalid", { reuse: true, meta: live });
  use("s2", TV); use("s2late", TV);
  // Alive through its use, but not given out for 6 hours: forgotten as the resource's link.
  for (let i = 0; i < 2; i++) { after(3.5 * HOUR); use("s2late", TV); }
  sweep();
  await mint("s2new", "ch5<_>2", "bob@example.invalid", { reuse: true, meta: live });
  use("s2late", TV); use("s2new", CAST);
  after(6 * HOUR);
  use("s2new", CAST); use("s2late", TV);
  after(6 * HOUR + 1);
  use("s2new", CAST);
  sweep();
  use("s2late", TV); use("film", TV); use(null, CAFE);

  if (share) { share.stop(); T.setTokenOwner(null); }
  return out;
}

// ---- which refusals ban, through the real route ----------------------------------------------------
async function bans() {
  const { proxy } = await import("@/routes/streaming/proxy");
  const handler = proxy.find((r) => r.path === "/api/proxy/stream")!.handler as any;
  const h = { response: () => ({ code: (n: number) => n }) };
  const out: any[] = [];
  const TRIES = 25;
  async function run(is: string, ip: string, token: () => string) {
    let bannedAfter: number | null = null;
    for (let n = 1; n <= TRIES && bannedAfter === null; n++) {
      let status: any;
      const seen = events(() => { status = handler(request(token(), ip), h); });
      assert.equal(await status, 401);
      assert.deepEqual(seen.filter((e) => e.kind !== "ip_banned").map((e) => e.kind), is === "unknown" ? ["stream_token_invalid"] : is === "wrong" ? ["stream_token_wrong_network"] : []);
      if (security.isBanned(ip)) bannedAfter = n;
    }
    out.push({ is, ip, tries: TRIES, bannedAfter });
  }
  await run("unknown", "203.0.113.50", () => crypto.randomBytes(16).toString("hex"));
  await run("unknown", "192.168.1.50", () => crypto.randomBytes(16).toString("hex"));
  const old = T.mintStreamToken("http://cdn.invalid/old", "v");
  now += 6 * HOUR + 1;
  await run("ended", "203.0.113.51", () => old);
  const other = T.mintStreamToken("http://cdn.invalid/other", "v");
  T.resolveStreamTokenFor(request(other, "203.0.113.1"), other);
  await run("wrong", "203.0.113.52", () => other);
  assert.equal(out[0].bannedAfter !== null, true);
  return out;
}

// ---- the hand-over failing ------------------------------------------------------------------------
async function handOverFails() {
  const TV = "192.168.1.20", PHONE = "203.0.113.9";
  const minuteLater = (share: any) => { now += 61_000; share.letGo(); };
  // `verdict`: what the front door found when it passed the request on.
  const use = (o: any, share: any, token: string, ip: string, verdict = o.resolve(token, ip)) => {
    const r = request(token, ip);
    if (verdict) share.read(r, JSON.stringify(verdict));
    let entry: any;
    const seen = events(() => { entry = T.streamTokenFromRequest(r); });
    return { entry, known: Boolean(r.app.streamTokenKnown), seen };
  };

  // Made before the owner answers at all: works here, then goes over.
  let o = standIn();
  const early = T.mintStreamToken("http://cdn.invalid/early", "v");
  o.state.down = true;
  let share = createTokenShare(o.call as any, false);
  T.setTokenOwner(share);
  await share.send();
  assert.equal(share.active(), false);
  assert.equal(use(o, share, early, TV, null).entry.resource, "http://cdn.invalid/early");
  o.state.down = false;
  await share.send();
  assert.equal(share.active(), true);
  assert.equal(o.held.get(early).firstIp, TV, "the network it was used from here goes with it");
  minuteLater(share);
  assert.equal(T.heldToken(early), undefined);
  assert.equal(use(o, share, early, PHONE).seen[0].kind, "stream_token_wrong_network");

  // Down in the middle: what the owner has plays on, new links work from here, live links stay the same.
  const segment = () => T.mintOrReuseStreamToken("ch<_>1", "v", undefined, { label: "Ch" });
  const s = segment();
  await share.send();
  minuteLater(share);
  assert.ok(!T.heldToken(s) && use(o, share, s, TV).entry);
  o.state.down = true;
  const fresh = T.mintStreamToken("http://cdn.invalid/fresh", "v");
  await share.send();
  assert.ok(use(o, share, early, TV).entry, "looked up in the front door: no message");
  assert.ok(use(o, share, fresh, TV).entry);
  minuteLater(share);
  assert.ok(T.heldToken(fresh), "not let go while it cannot be told");
  assert.equal(segment(), s);
  assert.equal(T.heldToken(s)?.firstIp, TV, "made again here, with its network");
  assert.equal(use(o, share, s, PHONE, { id: s, is: "ended" }).entry, null);
  o.state.down = false;
  await share.send();
  assert.equal(o.held.get(fresh).firstIp, TV);
  assert.equal(o.held.get(s).label, "Ch");
  minuteLater(share);
  assert.ok(!T.heldToken(fresh) && !T.heldToken(s));

  // On its way: asked for before the owner had it, answered after.
  const racing = T.mintStreamToken("http://cdn.invalid/racing", "v");
  const before = o.resolve(racing, TV);
  assert.equal(before.is, "unknown");
  await share.send();
  assert.ok(use(o, share, racing, TV, before).entry);
  assert.equal(use(o, share, racing, TV, { id: early, is: "found", entry: { resource: "http://x.invalid" } }).entry.resource, "http://cdn.invalid/racing", "another token's verdict is not used");

  // What the owner does not take, or cannot read, stays here for good.
  const odd = T.mintStreamToken("http://cdn.invalid/odd", "v", undefined, { label: ["a", "b"] as any });
  const half = T.mintStreamToken("http://cdn.invalid/half", "v", undefined, { label: "\ud83d" });
  await share.send();
  assert.ok(!o.held.has(odd) && !o.held.has(half));
  for (let i = 0; i < 3; i++) { minuteLater(share); await share.send(); }
  assert.ok(use(o, share, odd, TV).entry && use(o, share, half, TV).entry);
  const calls = o.state.calls.length;
  await share.send();
  assert.equal(o.state.calls.length, calls, "and is not sent again");

  // The owner lost it: the resource gets a new link.
  o.held.delete(s);
  segment();
  await share.send();
  assert.notEqual(segment(), s);

  // Asked for when no verdict came; and when that fails it is nobody's fault.
  const asked = request(early, TV);
  await share.ask(asked, early, TV);
  assert.ok(T.streamTokenFromRequest(asked));
  o.state.down = true;
  const unsure = request(early, TV);
  await share.ask(unsure, early, TV);
  assert.equal(T.streamTokenFromRequest(unsure), null);
  assert.equal(unsure.app.streamTokenKnown, true, "not counted toward a ban");
  share.stop();
  T.setTokenOwner(null);

  // An older front door: everything stays here.
  o = standIn();
  o.state.old = true;
  share = createTokenShare(o.call as any, false);
  T.setTokenOwner(share);
  await share.send();
  const mine = T.mintStreamToken("http://cdn.invalid/mine", "v");
  minuteLater(share);
  assert.ok(T.heldToken(mine) && T.resolveStreamTokenFor(request(mine, TV), mine));
  assert.equal(o.state.calls.length, 1);
}

// ---- through hapi, as behind the front door -----------------------------------------------------------
async function throughHapi() {
  const o = standIn();
  now = realNow();
  // The control socket's calls, answered here.
  const real = http.request;
  (http as any).request = (options: any, done: (res: any) => void) => {
    const req: any = new EventEmitter();
    req.end = (payload: Buffer) => {
      assert.equal(options.headers["x-portalcast-front"], FRONT);
      now = realNow();
      o.call(options.method, options.path, JSON.parse(String(payload))).then((v) => [200, v], () => [500, {}]).then(([status, v]) => {
        const res: any = new EventEmitter();
        res.statusCode = status;
        done(res);
        res.emit("data", Buffer.from(JSON.stringify(v)));
        res.emit("end");
      });
    };
    req.destroy = () => {};
    return req;
  };
  const Hapi = (await import("@hapi/hapi")).default;
  const { registerFrontDoor } = await import("@/infra/frontDoor");
  const { streamTracker } = await import("@/services/StreamTracker");
  const server = Hapi.server();
  registerFrontDoor(server);
  registerStreamTokens(server);
  let headers: any;
  server.route({
    method: "GET", path: "/api/proxy/stream",
    handler: (r) => { headers = r.headers; const e = T.streamTokenFromRequest(r); return { resource: e?.resource ?? null, known: Boolean(r.app.streamTokenKnown) }; },
  });
  server.route({ method: "GET", path: "/player/{id}", handler: (r) => ({ resource: T.resolveStreamTokenFor(r, r.params.id.replace(/\.ts$/, ""))?.resource ?? null }) });
  const settle = () => new Promise((r) => realTimeout(r, 30));
  await settle();
  const front = { "x-portalcast-front": FRONT, "x-portalcast-peer": "203.0.113.9" };
  const get = async (url: string, more: Record<string, string> = {}) => JSON.parse((await server.inject({ url, headers: { ...front, ...more } })).payload);

  const token = T.mintStreamToken("http://cdn.invalid/é✓", "v");
  await settle();
  assert.ok(o.held.has(token), "handed over at once");
  T.letTokenGo(token);
  const puts = o.state.calls.length;
  // With the verdict in the header: no call.
  const verdict = Buffer.from(`${FRONT}.${JSON.stringify(o.resolve(token, "203.0.113.9"))}`, "utf8").toString("latin1");
  assert.equal((await get(`/api/proxy/stream?t=${token}`, { "x-portalcast-stream": verdict })).resource, "http://cdn.invalid/é✓");
  assert.equal(headers["x-portalcast-stream"], undefined, "no handler sees it");
  assert.equal(o.state.calls.length, puts);
  // Without: one question. On both kinds of links.
  assert.equal((await get(`/api/proxy/stream?t=${token}`)).resource, "http://cdn.invalid/é✓");
  assert.equal((await get(`/player/${token}.ts`)).resource, "http://cdn.invalid/é✓");
  assert.equal(o.state.calls.length, puts + 2);
  // A client's own header is not believed, and is gone too.
  const wrong = crypto.randomBytes(16).toString("hex");
  for (const forged of [`${"0".repeat(64)}.`, "", "."]) {
    const own = `${forged}${JSON.stringify({ id: wrong, is: "found", entry: { resource: "http://evil.invalid" } })}`;
    assert.deepEqual(await get(`/api/proxy/stream?t=${wrong}`, { "x-portalcast-stream": own }), { resource: null, known: false });
    assert.equal(headers["x-portalcast-stream"], undefined);
  }
  // Not a token: nobody is asked.
  const before = o.state.calls.length;
  await get("/api/proxy/stream?t=guess"); await get(`/api/proxy/stream?t=${token}&t=${token}`); await get("/api/proxy/stream");
  assert.equal(o.state.calls.length, before);

  // Reports of streams served in Rust.
  const report = { seq: 1, touches: [{ type: "proxy", ip: "10.0.0.2", resource: "http://cdn.invalid/a", user: "v", meta: { kind: "movie", label: "A", category: null } }], results: [] };
  const post = (payload: any, more: Record<string, string> = {}) => server.inject({ method: "POST", url: "/__front/stream-events", payload, headers: { ...front, ...more } });
  assert.equal((await post(report)).statusCode, 404);
  assert.equal((await post(report, { "x-portalcast-call": FRONT })).statusCode, 200);
  assert.deepEqual(streamTracker.list().map((s) => [s.type, s.user, s.label, s.category]), [["proxy", "v", "A", null]]);
  assert.equal((await post({ ...report, touches: [{ ...report.touches[0], ip: "10.0.0.3" }] }, { "x-portalcast-call": FRONT })).statusCode, 200);
  assert.equal(streamTracker.count(), 1, "the same number again is not applied");
  assert.equal((await post({ seq: 2 }, { "x-portalcast-call": FRONT })).statusCode, 400);
  (http as any).request = real;
}

// ---- how much ------------------------------------------------------------------------------------------
async function measure() {
  v8.setFlagsFromString("--expose_gc");
  const gc = vm.runInNewContext("gc") as () => void;
  const N = 50_000;
  const channel = (i: number) => {
    const cmd = `http://portal.invalid:8080/live/some.viewer.name/some-password/${100_000 + i}.ts`;
    return T.mintStreamToken(cmd, `viewer${i % 5}@example.invalid`, undefined, { kind: "live", label: `Channel number ${i} HD`, category: `Group ${i % 60}`, itemType: "live", itemId: String(100_000 + i), resolve: { cmd } });
  };
  gc(); const start = process.memoryUsage().heapUsed;
  const ids: string[] = [];
  for (let i = 0; i < N; i++) ids.push(channel(i));
  gc(); const heap = process.memoryUsage().heapUsed - start;
  const bytes = (id: string) => Buffer.byteLength(JSON.stringify({ id, ...T.heldToken(id) }));
  const segment = T.mintOrReuseStreamToken("http://portal.invalid:8080/live/some.viewer.name/some-password/100000.ts<_>123456", "viewer1@example.invalid");
  const part = JSON.stringify({ id: ids[0], is: "found", entry: T.heldToken(ids[0]) });
  const t0 = process.hrtime.bigint();
  for (let i = 0; i < 100_000; i++) JSON.parse(Buffer.from(part, "latin1").toString("utf8"));
  const us = Number(process.hrtime.bigint() - t0) / 1e3 / 100_000;
  console.log(`measured: ${N} channel tokens in Node ${(heap / 1e6).toFixed(1)} MB (${Math.round(heap / N)} bytes each); on the wire ${bytes(ids[0])} bytes a channel, ${bytes(segment)} a live segment; reading a header of ${part.length} bytes ${us.toFixed(1)} us`);
}

async function main() {
  await load();
  if (MODE === "alone") {
    const recorded = await steps(null);
    const banned = await bans();
    await measure();
    const run = (mode: string, out: string) => execFileSync(process.execPath, [...process.execArgv, self, mode, out], { stdio: ["ignore", "inherit", "inherit"] });
    const other = path.join(os.tmpdir(), `pc-stream-tokens-${process.pid}.json`);
    run("shared", other);
    const shared = JSON.parse(fs.readFileSync(other, "utf8"));
    fs.rmSync(other);
    assert.equal(shared.length, recorded.length);
    recorded.forEach((step, i) => assert.deepEqual(shared[i], step, `step ${i}`));
    run("door", "-");
    const kinds: Record<string, number> = {};
    for (const s of recorded) { const k = s.is ? `${s.op} ${s.is}` : s.op; kinds[k] = (kinds[k] ?? 0) + 1; }
    const file = path.join(here, "stream-tokens.json");
    fs.writeFileSync(file, `{"steps":[\n${recorded.map((s) => JSON.stringify(s)).join(",\n")}\n],"bans":${JSON.stringify(banned)}}\n`);
    console.log(`${recorded.length} steps`, kinds, banned, `${(fs.statSync(file).size / 1024).toFixed(0)} KB`);
  } else if (MODE === "shared") {
    fs.writeFileSync(process.argv[3], JSON.stringify(await steps(standIn())));
    await handOverFails();
    console.log("with an owner: the same; hand-over failures: ok");
  } else {
    await throughHapi();
    console.log("through hapi: ok");
  }
}
main().then(() => process.exit(0), (e) => { console.error(e); process.exit(1); });
