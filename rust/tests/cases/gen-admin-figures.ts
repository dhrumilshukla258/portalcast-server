// Writes rust/tests/cases/admin-figures.json: what Admin's figures say, as Node's own functions give
// them, for rust/crates/base/src/log.rs (logSafe.ts), watching.rs (StreamTracker.ts), portal_figures.rs
// (RequestMetrics.ts, linkTimings.ts, outboundTraffic.ts), portal_health.rs (portalHealth.ts) and
// admin_overview.rs (overview.ts, memory.ts).
//
// The network is shut BEFORE anything is loaded (the first import below), the clock and the timers are
// our own (Date, setInterval), the data is made up and lives in a temp folder. Per part:
//   clean, reasons, hosts  logSafe.ts's answers for texts with and without addresses and credentials
//   watching               touches and looks, all on whole 10 s (Node sweeps every 10 s, Rust the moment
//                          a session's idle time has passed: the two agree on those times)
//   figures                every call and look of the figures, in time order, with the hourly lines
//                          (every roll Node's timers made; [outbound] before [links])
//   health                 portalHealth.ts minute by minute while real traffic and the portal change
//   overview               the real route handler over a temp database; `outside` is what only other
//                          parts know, taken from its answer; `today.provider.askedBy` is "node" there,
//                          "rust" in Rust (the test sets it)
// Invented data only. Run: node scripts/in-temp.mjs rust/tests/cases/gen-admin-figures.ts
import "./provider-stand-in";
import crypto from "crypto";
import { createRequire } from "module";
import fs from "fs";
import os from "os";
import path from "path";

process.env.SQLITE_DB_PATH = fs.mkdtempSync(path.join(os.tmpdir(), "pc-gen-admin-figures-"));
process.env.JWT_SECRET = crypto.randomBytes(24).toString("hex");
process.env.LOG_LEVEL = "fatal";
for (const name of ["PORTALCAST_FRONT_TOKEN", "PORTALCAST_CONTROL_SOCKET", "PORTALCAST_CONTROL_PORT", "PORTALCAST_PROVIDER", "STREAM_IDLE_TIMEOUT_MS"]) delete process.env[name];
const here = path.dirname(new URL(import.meta.url).pathname.replace(/^\/([A-Za-z]:)/, "$1"));

// ---- the clock and the timers: before anything is loaded ------------------------------------------
const T0 = 1_800_000_000_000;
let clock = T0;
const RealDate = Date;
class FakeDate extends RealDate {
  constructor(...args: any[]) { if (args.length === 0) super(clock); else super(...(args as [any])); }
  static now() { return clock; }
}
(globalThis as any).Date = FakeDate;
const intervals: { fn: () => void; ms: number; next: number }[] = [];
(globalThis as any).setInterval = (fn: () => void, ms: number) => {
  intervals.push({ fn, ms, next: clock + ms });
  return { unref() { return this; }, ref() { return this; } };
};
(globalThis as any).clearInterval = () => {};

/** What the hourly timers said (Node's log lines of [outbound] and [links]). */
let hourLines: string[] = [];
const figSteps: any[] = [];
async function settle() { for (let i = 0; i < 12; i++) await new Promise((r) => setImmediate(r)); }
async function advanceTo(t: number) {
  for (;;) {
    const due = intervals.filter((i) => i.next <= t).sort((a, b) => a.next - b.next)[0];
    if (!due) break;
    clock = due.next;
    due.next += due.ms;
    due.fn();
    if (due.ms === 3_600_000) {
      const lines = hourLines.filter((l) => l.startsWith("[outbound]") || l.startsWith("[links]"));
      hourLines = [];
      let step = figSteps.find((s) => s.op === "roll" && s.at === clock - T0);
      if (!step) figSteps.push((step = { at: clock - T0, op: "roll", lines: [] }));
      step.lines.push(...lines);
      step.lines.sort((a: string, b: string) => (a.startsWith("[outbound]") ? -1 : b.startsWith("[outbound]") ? 1 : 0));
    }
  }
  clock = t;
}
const at = async (offset: number) => advanceTo(T0 + offset);

const out: Record<string, unknown> = {};

async function main() {
// ---- logSafe.ts ------------------------------------------------------------------------------------
const logSafe = await import("../../../src/infra/logSafe");
const texts = [
  "plain text", "", "a = b", "GET http://user:pw@portal.invalid:8080/c/?type=itv&password=pw2 failed",
  "see https://cdn.invalid/path/to/x.m3u8?token=abc123&x=1 and rtsp://cam.invalid/live?user=bob&pass=pw",
  "HTTP://Host.Invalid/Path", "RTMPS://stream.invalid/app/key", "udp://239.0.0.1:1234", "mms://m.invalid/x", "rtp://r.invalid",
  "xhttp://not.an.address/x", "ahttp://a/b", "_http://a/b", "(http://paren.invalid/x)", "ftp://nope.invalid/x",
  "http://h.invalid/", "http://h.invalid", "http://h.invalid?x=1", "http://h.invalid#frag", "http://h.invalid//", "http://h.invalid/a",
  "http://u:p@h.invalid:81/p", "http://u@h.invalid", "http://a@b@h.invalid/x", "http://h.invalid:abc/", "http://h.invalid:80abc/x",
  "http://[::1]:8080/x?y=1", "http://[2001:db8::1]/", "http://[zz]/x", "http://:80/x", "http://user:pw@/x", "http://@/x",
  "http://", "http://\"quoted", "http://<tag>", "http:// space", "http://a.invalid/x more", "text http://nb.invalid/y end",
  "http://hôtel.invalid/é", "line one http://a.invalid/x\nline two https://b.invalid/y?z=1", "http://a.invalid/x,http://b.invalid/y",
  "https://a.invalid/b?token=1&mac=00:11:22&x=2", "?apikey=", "?api_key=k&next=1", "?play_token=z", "x?USERNAME=Bob&Password=p", "&token=a&token=b",
  "?username=a?password=b", "?user=bob", "user=bob", "?users=bob", "?pwd=", "?mac=00:1A:79:00:00:01 end", "a?b=c&d=e",
  "?token=\"quoted\"", "?token='x'", "?token=<x>", "?token=a b", "http://h.invalid/p?pass=1&user=2&token=3",
  "Authorization: Bearer invented", "sent bearer invented, then", "Basic aW52ZW50ZWQ= was refused", "Set-Cookie: a=1; b=invented", '{"authorization":"Basic invented","x":1}',
  '{"password":"invented","x":1}', '{"password":"in\\"vented, twice","x":1}', '{"body":"{\\"token\\":\\"in vented\\",\\"y\\":2}"}', '{"password":"in"vented","x":1}', "{'pwd': 'in vented', 'x': 1}", '{"pass":5,"x":1}',
  "token=invented", "token = invented and more", "access_token=invented&x=1", "refreshToken: invented", "sid=invented key=invented monkey=kept", "session_key=invented", "openSubtitlesKey=invented", "passage: kept", "users: 5",
  "password=in\"vented&x=1", "password='in vented' x", "secret%3Dinvented&x=1",
  "u=http%3A%2F%2Fuser%3Ainvented%40a.invalid%2Fx&x=1", "HTTPS%253A%252F%252Fa.invalid%252Finvented end", "socks5://user:invented@p.invalid:1080", "ftp://a.invalid/invented", "ws://a.invalid/invented?x=1", "wss://a.invalid", "ffrt+x-y.z://a.invalid/b",
  "http://user:in\"vented@a.invalid/x", "http://user:in\",\"vented@a.invalid/x", "http://user:in/vented@a.invalid/x", "http://user:12/in@vented@a.invalid/x", "http://a.invalid/x@2x.png", "http://a.invalid:80/x@2x.png",
  "http://a.invalid/x?q=in\"vented", "<a href=\"http://a.invalid/x\">text</a>", "[\"http://a.invalid/x\", 1]", "http://…", "http://a.invalid) and more", "3:45 = 2%",
  "password:\tinvented", "password:\n invented next", "password:\u00a0invented", "Bearer\u00a0invented", "bearer\ninvented", "tokens=invented", '{"tokens":["a","invented"],"x":1}', '{"token":{"a":"invented"},"x":1}', "jwt=invented", "session=invented", "session_id: invented", "signature=invented", "password[]=invented&x=1",
  "ann:invented@a.invalid", "to ann:invented@[::1]:80 end", "at 10:30 mail bob@a.invalid", "http://ann:in vented@a.invalid/x", "http://a.invalid:80 for bob", "http://a.invalid:80/x for bob@b.invalid", "password%253Dinvented&x=1", "password%25253Ainvented",
  '["Host","a.invalid","Authorization","Basic invented","Accept","b"]', "['cookie', 'a=invented']", "a://',a://',a://'", "a://b@c a://d", "x ".repeat(2100), `${"x ".repeat(1990)}password=${"y".repeat(100)}`, "z".repeat(4001), `${"é".repeat(3990)} ${"😀".repeat(20)}`,
  "GET /live/invented/invented/1.ts 404", "/movie/invented/invented/2.mkv?x=1", "/series/list and /movies/a/b/c", "/live/one", "<password>invented</password><x>kept</x>", '<ns:token type="a">invented</ns:token>', "<pass><![CDATA[invented]]></pass>", "<passage>kept</passage>",
  "already https://a.invalid/…", "failed: ECONNRESET at http://p.invalid:8080/portal.php?type=stb&action=handshake&token=BEARER",
];
out.clean = texts.map((text) => ({ in: text, out: logSafe.withoutAddresses(text) }));
out.logged = [
  { password: "invented", smtpPass: ["invented"], token: { a: 1 }, sid: 5, api_key: null, groupKey: "kept", users: 3, tokens: 3, monkey: "kept" }, { "http://user:invented@a.invalid/": 1, nested: [{ link: "http://a.invalid/x", user: "invented" }] },
  { rawHeaders: ["Host", "a.invalid", "Authorization", "invented", "X-Token", "invented", "Accept", "b"], words: ["user", "admin"] },
  { Authorization: "invented", cookies: [], at: { userName: "invented", users: 2 } },
].map((given) => ({ in: given, out: logSafe.loggable(given) }));
out.reasons = [
  [{ response: { status: 429 } }], [{ status: 503 }], [{ response: { status: 0 }, message: "x" }],
  [{ code: "ECONNRESET", message: "socket hang up" }], [{ code: "ETIMEDOUT", message: "connect ETIMEDOUT 203.0.113.5:80" }],
  [{ code: "ENOTFOUND", message: "getaddrinfo ENOTFOUND ENOTFOUND" }], [{ message: "GET http://u:p@a.invalid/x?token=t failed" }],
  [{ cause: { code: "ECONNREFUSED" }, message: "fetch failed" }], [{ message: "x".repeat(400) }], [{ code: "E1" }], ["a string error"],
  [{ message: "café http://h.invalid/p?password=pw" }],
].map(([err]: any) => ({
  status: err?.response?.status ?? err?.status ?? null, code: err?.code ?? err?.cause?.code ?? null,
  message: String(err?.message ?? err), out: logSafe.reasonOf(err),
}));
// reasonOf wants the status as the client gives it; a status of 0 is "none" in both.
out.hosts = ["http://h.invalid/x", "https://h.invalid:8443/x", "http://h.invalid:80/x", "https://h.invalid:443", "no address here", "x http://a.invalid/p y", "ftp://f.invalid/x", "HTTP://UP.INVALID/x", "http://[::1]:3000/a", "http://", "http://a b"]
  .map((text) => ({ in: text, host: logSafe.hostOf(text), label: logSafe.hostLabel(text) }));

// ---- the modules ---------------------------------------------------------------------------------
const { initDB, sequelize } = await import("../../../src/db");
await initDB();
const settings = await import("../../../src/config/settings");
await settings.loadSettings();
const { streamTracker } = await import("../../../src/services/StreamTracker");
const { requestMetrics } = await import("../../../src/services/RequestMetrics");
const { recordLinkTime, linkTimingSummary } = await import("../../../src/services/linkTimings");
const outbound = await import("../../../src/services/outboundTraffic");
const { setLogBroadcaster } = await import("../../../src/infra/logger");
setLogBroadcaster((_level: string, message: string) => { hourLines.push(message); });
const { memoryNow } = await import("../../../src/infra/memory");
const health = await import("../../../src/services/portalHealth");
out.memoryKeys = Object.keys(memoryNow());

const figures = {
  async asked(offset: number, category: string, ok: boolean, status?: number) {
    await at(offset);
    requestMetrics.record(category as any, ok ? "success" : "error", status);
    figSteps.push({ at: offset, op: "asked", category, ok, status: status ?? null });
  },
  async outbound(offset: number, kind: string) {
    await at(offset);
    outbound.countOutbound("http://x.invalid/", undefined, kind);
    figSteps.push({ at: offset, op: "outbound", kind });
  },
  async link(offset: number, kind: string, ms: number, ok: boolean) {
    await at(offset);
    recordLinkTime(kind as any, ms, ok);
    figSteps.push({ at: offset, op: "link", kind, ms, ok });
  },
  async look(offset: number, since: number) {
    await at(offset);
    figSteps.push({
      at: offset, op: "look", since,
      snapshot: JSON.parse(JSON.stringify(requestMetrics.snapshot())),
      links: JSON.parse(JSON.stringify(linkTimingSummary(since))),
      outbound: JSON.parse(JSON.stringify(outbound.outboundStats())),
    });
  },
};

// ---- the overview ----------------------------------------------------------------------------------
const touchLog: any[] = [];
function touch(offset: number, type: "proxy" | "live" | "vod", ip: string, resource: string, user?: string | null, meta?: any) {
  streamTracker.touch(type, ip, resource, user, meta);
  return { at: offset, type, ip, resource, user: user ?? null, kind: meta?.kind ?? null, label: meta?.label ?? null, category: meta?.category ?? null };
}
const { overviewRoutes } = await import("../../../src/routes/admin/overview");
const { createJWT } = await import("../../../src/auth/jwt");
const { User } = await import("../../../src/models/User");
const { StreamFailure } = await import("../../../src/models/StreamFailure");
const { SecurityEvent } = await import("../../../src/models/SecurityEvent");
const { LocalItem } = await import("../../../src/models/LocalItem");
const dump = async (sql: string) => JSON.parse(JSON.stringify(await sequelize.query(sql, { type: "SELECT" as any })));
const tables = async () => ({
  users: await dump("SELECT isActive, lastLogin FROM users"),
  stream_failures: await dump("SELECT dismissed, autoHidden, failureCount FROM stream_failures"),
  security_events: await dump("SELECT kind, createdAt FROM security_events"),
  local_items: await dump("SELECT missingSince, matchedTmdbId FROM local_items"),
});
async function overviewCase(name: string, offset: number) {
  await at(offset);
  const token = createJWT({ role: "admin" }, 3600);
  const h: any = { response: (body: any) => ({ code: (status: number) => ({ body, status }) }) };
  const answer = JSON.parse(JSON.stringify(await (overviewRoutes[0].handler as any)({ headers: { authorization: `Bearer ${token}` } }, h)));
  if (answer.status) throw new Error(`overview refused: ${JSON.stringify(answer)}`);
  const requests = figSteps.filter((s) => s.op === "asked").map(({ at, category, ok, status }) => ({ at, category, ok, status }));
  return {
    name, at: offset, tables: await tables(), touches: [...touchLog], requests, answer,
    outside: {
      failedJobs: answer.needs.failedJobs, runningJobs: answer.runningJobs, portalPace: answer.today.portalPace, signIn: answer.today.provider.signIn,
      dataIssues: answer.needs.dataIssues, connectedDevices: answer.today.connectedDevices, uptimeSeconds: answer.health.uptimeSeconds, memory: answer.health.memory,
    },
  };
}
const overview: any[] = [];

await at(0);
touchLog.push(touch(0, "live", "203.0.113.7", "chan-1", "anna", { kind: "live", label: "News One", category: "News" }));
touchLog.push(touch(0, "vod", "203.0.113.8", "film-9", "bob", { kind: "movie", label: "Film Nine", category: "Drama" }));
touchLog.push(touch(0, "proxy", "203.0.113.8", "film-9-part", "bob", { kind: "movie", label: "Film Nine", category: "Drama" }));
await figures.asked(2000, "live", true);
await figures.asked(2000, "epg", false, 429);
overview.push(await overviewCase("nothing in the tables", 10_000));

const day = (hours: number) => new Date(clock - hours * 3_600_000);
for (const hours of [1, 23, 25]) await User.create({ email: `u${hours}@example.invalid`, name: `U${hours}`, isActive: true, lastLogin: day(hours) } as any);
await User.create({ email: "never@example.invalid", name: "Never", isActive: true } as any);
for (const n of [1, 2]) await User.create({ email: `pending${n}@example.invalid`, name: `P${n}`, isActive: false } as any);
const failure = (itemId: string, extra: any) => StreamFailure.create({ profileId: 0, itemType: "movie", itemId, failureCount: 2, dismissed: false, autoHidden: false, ...extra } as any);
await failure("1", {}); await failure("2", {}); await failure("3", { dismissed: true }); await failure("4", { autoHidden: true }); await failure("5", { failureCount: 0 });
for (const [kind, hours] of [["forbidden", 1], ["ip_banned", 30], ["login_failed", 1], ["suspicious_request", 2], ["refresh_reuse", 23]] as [string, number][]) {
  await SecurityEvent.create({ kind, ip: "203.0.113.1", createdAt: day(hours) } as any);
}
const item = (name: string, extra: any) => LocalItem.create({ libraryId: 1, kind: "movie", root: "/media", relPath: name, name, ...extra } as any);
await item("a", {}); await item("b", {}); await item("c", { matchedTmdbId: 5 }); await item("d", { missingSince: day(3) });
await at(20_000);
touchLog.push(touch(20_000, "live", "203.0.113.9", "chan-2", null, { kind: undefined }));
await figures.asked(22_000, "movie", true);
await figures.asked(23_000, "series", false, 500);
overview.push(await overviewCase("rows and sessions", 30_000));
out.overview = overview;

// ---- Now watching: all on whole 10 s ------------------------------------------------------------
{
  const base = 200_000;
  const steps: any[] = [];
  const t = async (offset: number, ...args: [any, any, any, any?, any?]) => { await at(base + offset); steps.push({ at: base + offset, touch: touch(base + offset, ...args) }); };
  const look = async (offset: number) => {
    await at(base + offset);
    steps.push({
      at: base + offset, count: streamTracker.count(), sessions: streamTracker.list().map(({ key, ip, ...s }: any) => ({ ...s, startedAt: s.startedAt - T0, lastSeen: s.lastSeen - T0 })),
      rows: JSON.parse(JSON.stringify(await rowsOf())).map((r: any) => ({ ...r, startedAt: r.startedAt - T0 })),
    });
  };
  // overview.ts's "watching" is not exported: read it through the handler.
  const rowsOf = async () => {
    const token = createJWT({ role: "admin" }, 3600);
    const h: any = { response: (body: any) => ({ code: () => body }) };
    return (await (overviewRoutes[0].handler as any)({ headers: { authorization: `Bearer ${token}` } }, h)).watching;
  };
  await t(0, "proxy", "198.51.100.1", "film-a", "anna", { kind: "movie", label: "Film A", category: "Action" });
  await t(0, "live", "198.51.100.2", "chan-1", null, { kind: "live", label: "News", category: "News" });
  await t(0, "vod", "198.51.100.1", "film-a-2", "anna", { kind: "movie", label: "Film A", category: "Action" });
  await t(10_000, "proxy", "198.51.100.1", "film-a", undefined, undefined);
  await t(10_000, "live", "198.51.100.3", "chan-2", null, undefined);
  await t(10_000, "live", "198.51.100.3", "chan-2", null, undefined);
  await look(20_000);
  await t(50_000, "vod", "198.51.100.4", "show-b", "bob", { kind: "series", label: "Show B", category: "Drama" });
  await t(50_000, "proxy", "198.51.100.5", "asset", undefined, undefined);
  await look(60_000);
  await look(70_000);
  await look(80_000);
  await t(90_000, "live", "198.51.100.2", "chan-1", "carol", { label: "News Again" });
  await look(100_000);
  await look(120_000);
  await look(160_000);
  out.watching = { idle: settings.setting<number>("streamIdleTimeoutMs"), steps };
}

// ---- the figures: two thirds of a day of minutes --------------------------------------------------
{
  const base = 1_000_000;
  const cats = ["live", "movie", "series", "epg", "auth", "other"];
  const times = [310, 1250, 820, 1750, 1150, 999, 1000, 1400, 50, 2250, 1050];
  const kinds = ["portal itv/create_link", "tmdb api", "portal image", "stream or other", "portal vod/get_ordered_list", "imdb"];
  const lookAt = new Set([50, 130, 250, 400]);
  for (let m = 0; m <= 400; m++) {
    const o = base + m * 60_000;
    await at(o + 5_000);
    const bad = m % 7 === 3;
    await figures.asked(o + 5_000, cats[m % 6], !bad, bad ? [429, 500, 404][m % 3] : undefined);
    if (m % 5 === 0) await figures.asked(o + 5_000, cats[(m + 2) % 6], true);
    await figures.outbound(o + 6_000, kinds[m % 6]);
    if (m % 3 === 0) await figures.outbound(o + 6_000, kinds[(m + 1) % 6]);
    if (m % 2 === 0) await figures.link(o + 7_000, m % 4 === 0 ? "live" : m % 6 === 0 ? "other" : "movie", times[m % times.length], m % 11 !== 5);
    if (lookAt.has(m)) { await at(o + 30_000); await figures.look(o + 30_000, 3_600_000); }
  }
  await at(base + 410 * 60_000 + 30_000);
  await figures.look(base + 410 * 60_000 + 30_000, 24 * 3_600_000);
  await at(base + 410 * 60_000 + 2 * 3_600_000 + 30_000);
  await figures.look(base + 410 * 60_000 + 2 * 3_600_000 + 30_000, 3_600_000);
}

// ---- the portal's health --------------------------------------------------------------------------
{
  const { initialConfig } = await import("../../../src/config/server");
  (initialConfig as any).hostname = "portal.invalid";
  (initialConfig as any).providerType = "stalker";
  const { default: axios } = await import("axios");
  let up = true;
  let probes = 0;
  const adapter = async (config: any) => {
    probes++;
    if (!up) throw Object.assign(new Error("connect ECONNREFUSED 203.0.113.5:80"), { code: "ECONNREFUSED", config });
    return { status: 200, statusText: "OK", headers: {}, config, request: {}, data: {} };
  };
  // axios comes in two builds (import and require): the module may hold either.
  (axios.defaults as any).adapter = adapter;
  (createRequire(import.meta.url ?? __filename)("axios").defaults as any).adapter = adapter;
  const base = 40_000_000;
  const events = [
    { at: 100_000, answered: 90_000 }, { at: 700_000, up: false }, { at: 1_000_000, failed: 990_000 }, { at: 1_700_000, up: true },
    { at: 2_300_000, answered: 2_290_000 }, { at: 3_000_000, failed: 2_990_000, up: false }, { at: 3_200_000, answered: 3_190_000 }, { at: 4_000_000, up: true },
  ];
  const ticks: any[] = [];
  await at(base);
  health.startPortalHealth();
  await settle();
  const record = (offset: number) => {
    const s = health.iptvHealth();
    ticks.push({
      at: offset, online: s.iptv === "online", since: new RealDate(s.since).getTime() - T0,
      checked: s.checkedAt ? new RealDate(s.checkedAt).getTime() - T0 : null, probes,
    });
  };
  record(base);
  // Probes before the start of the script are not the script's: the Rust test starts at the first tick.
  for (let k = 1; k <= 90; k++) {
    const offset = base + k * 60_000;
    for (const e of events.filter((e) => base + e.at > base + (k - 1) * 60_000 && base + e.at <= offset)) {
      await at(base + e.at);
      if (e.up !== undefined) up = e.up;
      if (e.answered !== undefined) outbound.addFrontOutbound({ portalAnsweredAt: T0 + base + e.answered });
      if (e.failed !== undefined) outbound.addFrontOutbound({ portalFailedAt: T0 + base + e.failed });
    }
    await at(offset);
    await settle();
    record(offset);
  }
  out.health = {
    events: events.map((e) => ({ ...e, at: base + e.at, ...(e.answered !== undefined ? { answered: base + e.answered } : {}), ...(e.failed !== undefined ? { failed: base + e.failed } : {}) })),
    ticks,
  };
}

out.figures = { steps: figSteps };
fs.writeFileSync(path.join(here, "admin-figures.json"), JSON.stringify(out) + "\n");
const size = fs.statSync(path.join(here, "admin-figures.json")).size;
console.log(`${(out.clean as any[]).length} clean, ${figSteps.length} figure steps, ${(out.health as any).ticks.length} health ticks, ${overview.length} overviews, ${Math.round(size / 1024)} KB`);
process.exit(0);
}
main().catch((e) => { console.error(e); process.exit(1); });
