// Writes rust/tests/cases/guide.json: the TV guide routes (GET /api/v2/epg and /api/v2/epg/window,
// src/routes/stalkerV2/epg.ts on src/content/epgServe.ts) as Node answers them through hapi, with its
// security headers and GET caching (the same wrappers as gen-own-etag.ts). The tables Rust reads
// (epg_cache, config_profiles, and for the guides an admin chose channels and content_overrides) are dumped as {table: rows} for each stored guide; every request is
// recorded with a fixed clock (Date.now is replaced: the windows, the 12 h rule and the dropping of
// ended programmes all read it) and its status, headers and body (unpacked: Node's and Rust's gzip
// writers differ). `left: true` marks a request or a guide Rust must leave to Node.
// Run: node scripts/in-temp.mjs rust/tests/cases/gen-guide.ts
import fs from "fs";
import os from "os";
import path from "path";
import zlib from "zlib";

process.env.SQLITE_DB_PATH = fs.mkdtempSync(path.join(os.tmpdir(), "pc-gen-guide-"));
const here = path.dirname(new URL(import.meta.url).pathname.replace(/^\/([A-Za-z]:)/, "$1"));

const clock = { now: 0 };
const T0 = Date.UTC(2026, 11, 22, 10, 20, 0); // Tue 22 Dec 2026 10:20 UTC
const HOUR_MS = 3600_000;
const H0 = Math.floor(T0 / HOUR_MS) * 3600; // 10:00 in seconds
const h = (n: number) => H0 + Math.round(n * 3600); // n hours after 10:00 (seconds)
const sec = (ms: number) => Math.floor(ms / 1000);

const dateText = (ms: number) => new Date(ms).toISOString().replace("T", " ").replace("Z", " +00:00");
const prog = (name: string, s: number, e: number, extra: Record<string, unknown> = {}) => ({
  id: `p${s}`, name, descr: `About ${name}`, start_timestamp: s, stop_timestamp: e, ...extra,
});
/** `count` programmes of `len` hours in a row from `from` hours after 10:00. */
const run = (label: string, from: number, count: number, len = 1) =>
  Array.from({ length: count }, (_, i) => prog(`${label} ${i}`, h(from + i * len), h(from + (i + 1) * len)));

type Data = Record<string, unknown>;
// Object order as JSON.stringify writes it: whole-number ids first.
const mainGuide: Data = {
  "zeta-news": run("Zeta", -3, 30),
  "7": [
    prog("Long film", h(-0.5), h(6)),
    prog("Short after", h(1), h(1.5)),
    prog("Late first", h(3), h(3.5)),
    prog("Unsorted early", h(0), h(0.5)),
    prog("Ends on the hour", h(-1), h(1)),
    prog("Overlaps it", h(0.5), h(2.5)),
    prog("Same start A", h(4), h(4.5)),
    prog("Same start B", h(4), h(5)),
  ],
  "ÜberTV": [
    prog("Tagesschau – Nachrichten", h(0), h(0.5)),
    prog("日本のニュース", h(0.5), h(1)),
    prog("🎬 Film \"quoted\" \\ back\nnew\tline \u0001 </script>  ", h(1), h(3)),
    prog("", h(3), h(4)),
    { id: "noname", start_timestamp: h(4), stop_timestamp: h(5), name: null },
    { id: "nonamekey", start_timestamp: h(5), stop_timestamp: h(6) },
  ],
  "日本1": run("Nihon", 0, 4),
  "😀": run("Emoji", 0, 3),
  "Ａ": run("Fullwidth", 0, 3),
  'a"b': run("Quote", 0, 2),
  "back\\slash": run("Slash", 0, 2),
  "tab\tid": run("Tab", 0, 2),
  "0": run("Zero", 0, 2),
  "007": run("Padded", 0, 2),
  "4294967294": run("Biggest index", 0, 2),
  "4294967295": run("Past the indexes", 0, 2),
  "-1": run("Minus", 0, 2),
  "1.5": run("Dot", 0, 2),
  "": run("Empty id", 0, 2),
  strings: [
    prog("String times", 0, 0, { start_timestamp: String(h(0)), stop_timestamp: String(h(1)) }),
    prog("String fraction", 0, 0, { start_timestamp: `${h(1)}.75`, stop_timestamp: `${h(2)}.25` }),
    prog("Letters", 0, 0, { start_timestamp: "abc", stop_timestamp: "xyz" }),
    prog("Empty strings", 0, 0, { start_timestamp: "", stop_timestamp: "" }),
  ],
  fractions: [
    prog("Fraction times", 0, 0, { start_timestamp: h(0) + 0.9, stop_timestamp: h(1) + 0.4 }),
    prog("Tiny start", 0, 0, { start_timestamp: 0.5, stop_timestamp: h(2) }),
  ],
  bad: [
    prog("Zero start", 0, h(1)),
    prog("Negative start", -5, h(1)),
    prog("Null start", 0, 0, { start_timestamp: null, stop_timestamp: h(1) }),
    prog("Stop before start", h(2), h(1)),
    prog("Zero length", h(2), h(2)),
    { id: "nostart", name: "No start", stop_timestamp: h(1) },
    { id: "nostop", name: "No stop", start_timestamp: h(1) },
    null,
    5,
    "text",
    [1, 2],
    true,
    prog("Good one", h(1), h(2)),
  ],
  past: [prog("Over", h(-5), h(-4)), prog("Ended on the hour", h(-1), h(0))],
  justin: [prog("Ends a second in", h(-2), h(0) + 1), prog("Starts at the end", h(1.99), h(3))],
  empty: [],
  null: null,
  object: {},
  text: "none",
  future: [prog("Next day", h(30), h(31)), prog("Day after", h(60), h(61))],
  nested: [
    prog("Nested", h(0), h(1), { cast: ["A", { n: "B", r: [1, 2.5, null, true] }], meta: { a: { b: { c: [] } } }, rating: 8.5, "2": "int key", "10": "ten", "b": 1 }),
  ],
};

const edge: Data = {
  hourly: run("Edge", 0, 30),
};

/** Programmes round the EU (29 Mar 2026 01:00 UTC) and US (1 Nov 2026 06:00 UTC) clock changes and midnight. */
const dst = (center: number) => {
  const base = sec(center);
  const out: unknown[] = [];
  for (let i = -6; i < 40; i++) out.push(prog(`Slot ${i}`, base + i * 1800, base + (i + 1) * 1800));
  return out;
};
const MAR_NIGHT = Date.UTC(2026, 2, 28, 23, 30, 0);
const NOV_NIGHT = Date.UTC(2026, 10, 1, 5, 30, 0);
const MID = Date.UTC(2026, 11, 22, 22, 30, 0);
const dstGuide: Data = { eu: dst(MAR_NIGHT), "us:night": dst(NOV_NIGHT), midnight: dst(MID) };

interface Ask { name: string; url: string; headers?: Record<string, string>; at?: number; left?: boolean; keep?: string }
type Row = { profileId: number | null; ts: number; data: Data | string; kind?: "gzip" | "legacy" | "text" };
interface Set { name: string; at: number; profiles: { id: number; active: boolean }[]; rows: Row[];
  /** The list of the active profile, and which guide an admin chose: channel -> another channel, null: none. */
  channels?: string[]; choices?: Record<string, string | null> }
type Step = { set: Set } | { ask: Ask };

const A = (name: string, url: string, headers: Record<string, string> = {}, extra: Partial<Ask> = {}): { ask: Ask } => ({ ask: { name, url, headers, ...extra } });
const GZ = { "accept-encoding": "gzip" };
const DEFLATE = { "accept-encoding": "deflate" };

const idsLong = (before: number, id: string) => `${"9,".repeat(before)}${id}`;

const mainAsks = (): Step[] => [
  A("full, plain", "/api/v2/epg"),
  A("full, gzip", "/api/v2/epg", GZ),
  A("full, deflate", "/api/v2/epg", DEFLATE),
  A("full, gzip q=0 still counts", "/api/v2/epg", { "accept-encoding": "gzip;q=0" }),
  A("full, asked with a query", "/api/v2/epg?cache=bust%20it&x=1", GZ),
  A("full, bad query", "/api/v2/epg?x=%zz", GZ, { left: true }),
  A("window, default", "/api/v2/epg/window"),
  A("window, gzip", "/api/v2/epg/window", GZ),
  A("window, deflate", "/api/v2/epg/window", DEFLATE),
  A("window, identity only", "/api/v2/epg/window", { "accept-encoding": "identity" }),
  A("window, br only", "/api/v2/epg/window", { "accept-encoding": "br" }),
  A("window, gzip and deflate", "/api/v2/epg/window", { "accept-encoding": "gzip, deflate, br" }),
  A("window, GZIP upper case", "/api/v2/epg/window", { "accept-encoding": "GZIP" }),
  A("window, x-gzip", "/api/v2/epg/window", { "accept-encoding": "x-gzip" }),
  A("window, nogzip is not gzip", "/api/v2/epg/window", { "accept-encoding": "nogzip, deflate" }),
  A("window, gzipped is not gzip", "/api/v2/epg/window", { "accept-encoding": "gzipped" }),
  A("window, origin", "/api/v2/epg/window?hours=3", { origin: "https://app.example.org" }),
  A("window, 1 hour", "/api/v2/epg/window?hours=1", GZ),
  A("window, 6 hours", "/api/v2/epg/window?hours=6", GZ),
  A("window, 24 hours", "/api/v2/epg/window?hours=24", GZ),
  A("window, 25 hours is 24", "/api/v2/epg/window?hours=25", GZ),
  A("window, 0 hours is 6", "/api/v2/epg/window?hours=0", GZ),
  A("window, negative hours is 6", "/api/v2/epg/window?hours=-3", GZ),
  A("window, text hours is 6", "/api/v2/epg/window?hours=abc", GZ),
  A("window, empty hours is 6", "/api/v2/epg/window?hours=", GZ),
  A("window, 2.7 hours is 2", "/api/v2/epg/window?hours=2.7", GZ),
  A("window, 0.9 hours is 6", "/api/v2/epg/window?hours=0.9", GZ),
  A("window, huge hours is 24", "/api/v2/epg/window?hours=99999999999999999999", GZ),
  A("window, hex hours", "/api/v2/epg/window?hours=0x10", GZ, { left: true }),
  A("window, exponent hours", "/api/v2/epg/window?hours=1e1", GZ, { left: true }),
  A("window, hours twice", "/api/v2/epg/window?hours=2&hours=3", GZ, { left: true }),
  A("window, ids twice", "/api/v2/epg/window?ids=7&ids=zeta-news", GZ, { left: true }),
  A("window, a range", "/api/v2/epg/window", { range: "bytes=0-9" }, { left: true }),
  A("window, ids", "/api/v2/epg/window?ids=7", GZ),
  A("window, ids, plain", "/api/v2/epg/window?ids=7,zeta-news"),
  A("window, ids, deflate", "/api/v2/epg/window?ids=zeta-news,7&hours=12", DEFLATE),
  A("window, ids with spaces and gaps", "/api/v2/epg/window?ids=%20zeta-news%20,,%20,7,,", GZ),
  A("window, ids in another order is the same tag", "/api/v2/epg/window?ids=7,zeta-news,7", GZ),
  A("window, ids none known", "/api/v2/epg/window?ids=nope,nada", GZ),
  A("window, ids only commas is the whole guide", "/api/v2/epg/window?ids=,%20,", GZ),
  A("window, ids with a quote", "/api/v2/epg/window?ids=a%22b", GZ),
  A("window, ids unicode", "/api/v2/epg/window?ids=%C3%9CberTV,%E6%97%A5%E6%9C%AC1", GZ),
  A("window, ids sorted as UTF-16", "/api/v2/epg/window?ids=%F0%9F%98%80,%EF%BC%A1", GZ),
  A("window, ids with a tab", "/api/v2/epg/window?ids=tab%09id,back%5Cslash", GZ, { left: true }),
  A("window, ids with a backslash", "/api/v2/epg/window?ids=back%5Cslash", GZ),
  A("window, ids integer-like", "/api/v2/epg/window?ids=4294967295,0,007,-1,1.5,4294967294", GZ),
  A("window, ids empty id is never asked", "/api/v2/epg/window?ids=%20", GZ),
  A("window, the 5000th id counts", `/api/v2/epg/window?ids=${idsLong(4999, "7")}`, GZ),
  A("window, the 5001st id does not", `/api/v2/epg/window?ids=${idsLong(5000, "7")}`, GZ),
  A("window, 304 on the weak tag", "/api/v2/epg/window", { ...GZ, "if-none-match": "TAG:window" }),
  A("window, 304 on the strong form", "/api/v2/epg/window", { "if-none-match": "STRONG:window" }),
  A("window, 304 in a list", "/api/v2/epg/window", { "if-none-match": 'W/"x" , LIST:window ,"y"' }),
  A("window, 304 on *", "/api/v2/epg/window", { "if-none-match": "*" }),
  A("window, 304 with origin", "/api/v2/epg/window", { "if-none-match": "TAG:window", origin: "https://app.example.org" }),
  A("window, another tag is a 200", "/api/v2/epg/window", { "if-none-match": 'W/"nope"' }),
  A("window, empty tag is a 200", "/api/v2/epg/window", { "if-none-match": "" }),
  A("window, another hours has another tag", "/api/v2/epg/window?hours=3", { "if-none-match": "TAG:window" }),
  A("window, ids 304", "/api/v2/epg/window?ids=7", { "if-none-match": "TAG:ids" }),
  A("window, ids 304 on *", "/api/v2/epg/window?ids=7,zeta-news", { "if-none-match": "*" }),
  A("full, 304", "/api/v2/epg", { ...GZ, "if-none-match": "TAG:full" }),
  A("full, 304 strong form, plain", "/api/v2/epg", { "if-none-match": "STRONG:full" }),
  A("full, 200 on another tag", "/api/v2/epg", { ...GZ, "if-none-match": 'W/"nope"' }),
  // The clock moves: later in the same hour, the next hour, across midnight, near the 12 h limit.
  A("later in the same hour", "/api/v2/epg/window", GZ, { at: T0 + 39 * 60_000 + 59_999 }),
  A("the next hour", "/api/v2/epg/window", GZ, { at: T0 + 40 * 60_000 }),
  A("the next hour, ids", "/api/v2/epg/window?ids=7", GZ, { at: T0 + 40 * 60_000 }),
  A("an hour that ends a programme exactly", "/api/v2/epg/window?hours=2", GZ, { at: Date.UTC(2026, 11, 22, 11, 30, 0) }),
  A("four hours on", "/api/v2/epg/window?hours=1", GZ, { at: Date.UTC(2026, 11, 22, 14, 5, 0) }),
  A("a day on, the guide ended", "/api/v2/epg/window?hours=24", GZ, { at: Date.UTC(2026, 11, 22, 21, 59, 0) }),
  A("just inside 12 hours", "/api/v2/epg/window", GZ, { at: T0 - 5 * 60_000 + 12 * HOUR_MS }),
  A("just past 12 hours, programmes left", "/api/v2/epg/window", GZ, { at: T0 - 5 * 60_000 + 12 * HOUR_MS + 1 }),
  A("just past 12 hours, programmes left, full", "/api/v2/epg", GZ, { at: T0 - 5 * 60_000 + 12 * HOUR_MS + 1 }),
  A("three days on, all has ended: no guide", "/api/v2/epg/window", GZ, { at: T0 + 72 * HOUR_MS }),
  A("three days on, full", "/api/v2/epg", GZ, { at: T0 + 72 * HOUR_MS }),
];

async function main() {
  const { initDB, sequelize } = await import("../../../src/db");
  await initDB();
  Date.now = () => clock.now;
  const { writeEpgCache } = await import("../../../src/infra/storage");
  const Hapi = await import("@hapi/hapi");
  const { serverConfig } = await import("../../../src/config/server");
  const { registerSecurityHeaders } = await import("../../../src/infra/webApp");
  const { registerHttpCaching } = await import("../../../src/infra/httpCaching");
  const { epgRoutes } = await import("../../../src/routes/stalkerV2/epg");
  const server = Hapi.server({ routes: serverConfig.routes });
  server.route(epgRoutes);
  registerSecurityHeaders(server);
  registerHttpCaching(server);

  const sql = (text: string, replacements: unknown[] = []) => sequelize.query(text, { replacements });
  const rows = async (sql: string) => (await sequelize.query(sql))[0] as Record<string, unknown>[];
  const gzipB64 = (text: string) => zlib.gzipSync(Buffer.from(text)).toString("base64");

  /** Replaces the stored guides; returns the tables as Rust reads them. */
  async function store(set: Set) {
    await sql("DELETE FROM epg_cache");
    await sql("DELETE FROM config_profiles");
    await sql("DELETE FROM channels");
    await sql("DELETE FROM content_overrides");
    for (const p of set.profiles) {
      await sql("INSERT INTO config_profiles (id, name, isActive, isEnabled, createdAt, updatedAt) VALUES (?, ?, ?, 1, ?, ?)", [p.id, `profile ${p.id}`, p.active ? 1 : 0, dateText(T0), dateText(T0)]);
    }
    const active = set.profiles.find((p) => p.active)?.id;
    for (const id of set.channels ?? []) {
      await sql("INSERT INTO channels (id, name, profileId, createdAt, updatedAt) VALUES (?, ?, ?, ?, ?)", [active === undefined ? id : `${active}_${id}`, `Channel ${id}`, active ?? null, dateText(T0), dateText(T0)]);
    }
    for (const [id, other] of Object.entries(set.choices ?? {})) {
      await sql("INSERT INTO content_overrides (item_key, item_type, hidden, target_category_id, createdAt, updatedAt) VALUES (?, 'guide', 0, ?, ?, ?)", [`guide_${id}`, other, dateText(T0), dateText(T0)]);
    }
    for (const r of set.rows) {
      if (r.kind === undefined || r.kind === "gzip") {
        if (typeof r.data === "string") {
          await sql("INSERT INTO epg_cache (timestamp, data, profileId, createdAt, updatedAt) VALUES (?, ?, ?, ?, ?)", [dateText(r.ts), gzipB64(r.data), r.profileId, dateText(T0), dateText(T0)]);
        } else {
          // The real writer: it destroys the profile's old rows first.
          await writeEpgCache({ timestamp: new Date(r.ts), data: r.data }, r.profileId ?? undefined);
          if (r.profileId === null) await sql("UPDATE epg_cache SET profileId = NULL WHERE profileId IS NULL");
        }
      } else {
        const text = typeof r.data === "string" ? r.data : JSON.stringify(r.data);
        await sql("INSERT INTO epg_cache (timestamp, data, profileId, createdAt, updatedAt) VALUES (?, ?, ?, ?, ?)", [dateText(r.ts), text, r.profileId, dateText(T0), dateText(T0)]);
      }
    }
    return { epg_cache: await rows("SELECT * FROM epg_cache ORDER BY id"), config_profiles: await rows("SELECT * FROM config_profiles ORDER BY id"),
      ...(set.choices ? { channels: await rows("SELECT * FROM channels ORDER BY rowid"), content_overrides: await rows("SELECT * FROM content_overrides ORDER BY rowid") } : {}) };
  }

  const sizeCheck: number[] = [];
  const scenarios: { name: string; steps: unknown[] }[] = [];

  async function play(name: string, steps: Step[]) {
    const out: unknown[] = [];
    // The tags a later request names: learnt by asking once the same way, or kept from an earlier answer.
    let tags: Record<string, string> = {};
    const kept: Record<string, string> = {};
    for (const step of steps) {
      if ("set" in step) {
        clock.now = step.set.at;
        tags = {};
        const tables = await store(step.set);
        out.push({ set: { name: step.set.name, at: step.set.at, tables } });
        continue;
      }
      const a = step.ask;
      if (a.at !== undefined) { clock.now = a.at; tags = {}; }
      const headers = { ...(a.headers ?? {}) };
      for (const k of Object.keys(headers)) {
        const v = headers[k];
        const old = /KEPT:(\w+)/.exec(v);
        if (old) { headers[k] = v.replace(old[0], kept[old[1]]); continue; }
        const m = /(TAG|STRONG|LIST):(window|ids|full)/.exec(v);
        if (!m) continue;
        const kind = m[2];
        if (!tags[kind]) {
          const probe = await server.inject({ method: "GET", url: kind === "full" ? "/api/v2/epg" : kind === "ids" ? "/api/v2/epg/window?ids=7" : "/api/v2/epg/window", headers: GZ });
          tags[kind] = String(probe.headers.etag);
        }
        const tag = tags[kind];
        headers[k] = v.replace(m[0], m[1] === "STRONG" ? tag.replace(/^W\//, "") : tag);
      }
      const res = await server.inject({ method: "GET", url: a.url, headers });
      if (a.keep) kept[a.keep] = String(res.headers.etag);
      const outHeaders: Record<string, string> = {};
      for (const [k, v] of Object.entries(res.headers)) {
        if (["date", "connection", "keep-alive", "x-iptv", "x-catalog-version", "x-home-version"].includes(k)) continue;
        outHeaders[k] = String(v);
      }
      const enc = outHeaders["content-encoding"];
      const raw = res.rawPayload;
      const text = (enc === "gzip" ? zlib.gunzipSync(raw) : enc === "deflate" ? zlib.inflateSync(raw) : raw).toString("utf8");
      const answer: Record<string, unknown> = { status: res.statusCode, headers: outHeaders };
      if (text.length > 1200) answer.gz = gzipB64(text); else answer.body = text;
      out.push({ ask: { name: a.name, url: a.url, headers, at: clock.now, left: a.left === true, answer } });
    }
    scenarios.push({ name, steps: out });
  }

  const goodSet = (name: string, data: Data, extra: Partial<Set> = {}): { set: Set } => ({
    set: { name, at: T0, profiles: [{ id: 1, active: true }], rows: [{ profileId: 1, ts: T0 - 5 * 60_000, data }], ...extra },
  });

  // 1. The real guide shape, through every way of asking.
  await play("a guide with odd channels", [goodSet("main", mainGuide), ...mainAsks()]);

  // 2. No guide, an empty one, a stale one.
  await play("no stored guide", [
    { set: { name: "none", at: T0, profiles: [{ id: 1, active: true }], rows: [] } },
    A("full", "/api/v2/epg", GZ), A("window", "/api/v2/epg/window", GZ), A("window, 3 hours", "/api/v2/epg/window?hours=3"),
    A("window, ids", "/api/v2/epg/window?ids=1", GZ), A("full, plain", "/api/v2/epg"),
    A("full, 304 request still answers []", "/api/v2/epg", { "if-none-match": "*" }),
  ]);
  await play("an empty guide", [
    goodSet("empty", {}),
    A("full", "/api/v2/epg", GZ), A("full, plain", "/api/v2/epg"), A("window", "/api/v2/epg/window", GZ),
    A("window, plain", "/api/v2/epg/window"), A("window, ids", "/api/v2/epg/window?ids=1", GZ),
  ]);
  await play("a stale guide", [
    goodSet("13 hours old", { "1": run("Old", 0, 3) }, { rows: [{ profileId: 1, ts: T0 - 13 * HOUR_MS, data: { "1": run("Old", 0, 3) } }] }),
    A("full", "/api/v2/epg", GZ), A("window", "/api/v2/epg/window", GZ), A("window, ids", "/api/v2/epg/window?ids=1", GZ),
    goodSet("13 hours old and over", { "1": run("Over", -3, 3) }, { rows: [{ profileId: 1, ts: T0 - 13 * HOUR_MS, data: { "1": run("Over", -3, 3) } }] }),
    A("over: full", "/api/v2/epg", GZ), A("over: window", "/api/v2/epg/window", GZ),
  ]);

  // 3. Which stored guide: the active profile's, any when none is active, the newest.
  const p1 = { "1": run("One", 0, 3) };
  const p2 = { "2": run("Two", 0, 3) };
  await play("the active profile's guide", [
    { set: { name: "two profiles", at: T0, profiles: [{ id: 1, active: false }, { id: 2, active: true }], rows: [{ profileId: 1, ts: T0 - 60_000, data: p1 }, { profileId: 2, ts: T0 - 120_000, data: p2 }] } },
    A("window", "/api/v2/epg/window", GZ), A("full", "/api/v2/epg", GZ), A("window, ids of the other profile", "/api/v2/epg/window?ids=1", GZ),
    { set: { name: "the active one has none", at: T0, profiles: [{ id: 1, active: false }, { id: 2, active: true }], rows: [{ profileId: 1, ts: T0 - 60_000, data: p1 }] } },
    A("window, none", "/api/v2/epg/window", GZ), A("full, none", "/api/v2/epg", GZ),
    { set: { name: "no profile is active", at: T0, profiles: [{ id: 1, active: false }, { id: 2, active: false }], rows: [{ profileId: 1, ts: T0 - 60_000, data: p1 }, { profileId: 2, ts: T0 - 30_000, data: p2 }] } },
    A("window, the newest of any", "/api/v2/epg/window", GZ), A("full, the newest of any", "/api/v2/epg", GZ),
    { set: { name: "no profiles at all", at: T0, profiles: [], rows: [{ profileId: null, ts: T0 - 60_000, data: p1 }] } },
    A("window, a guide without a profile", "/api/v2/epg/window", GZ), A("full, a guide without a profile", "/api/v2/epg", GZ),
  ]);

  // 4. A guide stored the old way (plain text, not compressed), and a refresh.
  await play("an old uncompressed row", [
    { set: { name: "plain text", at: T0, profiles: [{ id: 1, active: true }], rows: [{ profileId: 1, ts: T0 - 60_000, kind: "legacy", data: { "5": run("Legacy", 0, 4), a: run("Letters", 1, 2) } }] } },
    A("window", "/api/v2/epg/window", GZ), A("window, plain", "/api/v2/epg/window"), A("full", "/api/v2/epg", GZ), A("full, plain", "/api/v2/epg"),
  ]);
  await play("a guide that is refreshed", [
    goodSet("first guide", { "1": run("First", 0, 4) }),
    A("window before", "/api/v2/epg/window", GZ, { keep: "old" }),
    A("full before", "/api/v2/epg", GZ),
    { set: { name: "second guide", at: T0 + 30 * 60_000, profiles: [{ id: 1, active: true }], rows: [{ profileId: 1, ts: T0 + 29 * 60_000, data: { "1": run("Second", 0, 4), "2": run("New channel", 0, 2) } }] } },
    A("window after, the old tag", "/api/v2/epg/window", { ...GZ, "if-none-match": "KEPT:old" }),
    A("full after", "/api/v2/epg", GZ),
    A("window, ids after", "/api/v2/epg/window?ids=2", GZ),
  ]);

  // 5. Dates: midnight, and the clock changes (everything is UTC seconds, so they change nothing).
  await play("windows across midnight and a clock change", [
    { set: { name: "eu change", at: MAR_NIGHT, profiles: [{ id: 1, active: true }], rows: [{ profileId: 1, ts: MAR_NIGHT - 10 * 60_000, data: dstGuide }] } },
    A("window at 23:30, 6 hours", "/api/v2/epg/window", GZ),
    A("window at 23:30, 1 hour", "/api/v2/epg/window?hours=1", GZ),
    A("window at 23:30, 12 hours, ids", "/api/v2/epg/window?hours=12&ids=eu", GZ),
    A("window after midnight", "/api/v2/epg/window?hours=3", GZ, { at: Date.UTC(2026, 2, 29, 0, 59, 59, 999) }),
    A("window as the clocks change", "/api/v2/epg/window?hours=3", GZ, { at: Date.UTC(2026, 2, 29, 1, 0, 0) }),
    A("window after the change", "/api/v2/epg/window?hours=24", GZ, { at: Date.UTC(2026, 2, 29, 4, 30, 0) }),
    { set: { name: "us change", at: NOV_NIGHT, profiles: [{ id: 1, active: true }], rows: [{ profileId: 1, ts: NOV_NIGHT - 10 * 60_000, data: dstGuide }] } },
    A("window before the US change", "/api/v2/epg/window?hours=3", GZ),
    A("window over the US change", "/api/v2/epg/window?hours=2&ids=us%3Anight", GZ, { at: Date.UTC(2026, 10, 1, 5, 59, 59) }),
    { set: { name: "midnight", at: MID, profiles: [{ id: 1, active: true }], rows: [{ profileId: 1, ts: MID - 10 * 60_000, data: dstGuide }] } },
    A("window at 22:30 over midnight", "/api/v2/epg/window?hours=6", GZ),
    A("window at 22:30, 24 hours", "/api/v2/epg/window?hours=24", GZ),
    A("window at 00:00:00 sharp", "/api/v2/epg/window?hours=1", GZ, { at: Date.UTC(2026, 11, 23, 0, 0, 0) }),
  ]);

  // 6. Guides with an odd programme, and those Rust leaves to Node.
  const oddGuides: [string, string][] = [
    ["a key twice in a programme", `{"1":[{"name":"A","name":"B","start_timestamp":${h(0)},"stop_timestamp":${h(1)}}]}`],
    ["an exponent", `{"1":[{"name":"A","start_timestamp":${h(0)},"stop_timestamp":${h(1)},"x":1e21}]}`],
    ["an escape JavaScript writes another way", `{"1":[{"name":"A\\/B","start_timestamp":${h(0)},"stop_timestamp":${h(1)}}]}`],
    ["a time as true", `{"1":[{"name":"A","start_timestamp":true,"stop_timestamp":${h(1)}}]}`],
    ["a time past 32 bits", `{"1":[{"name":"A","start_timestamp":${h(0)},"stop_timestamp":4294967296}]}`],
    ["a time as text with a unit", `{"1":[{"name":"A","start_timestamp":"${h(0)}s","stop_timestamp":${h(1)}}]}`],
  ];
  for (const [name, text] of oddGuides) {
    await play(`odd: ${name}`, [
      { set: { name, at: T0, profiles: [{ id: 1, active: true }], rows: [{ profileId: 1, ts: T0 - 60_000, data: text }] } },
      A("window", "/api/v2/epg/window", GZ),
      A("full", "/api/v2/epg", GZ),
    ].map((s) => s as Step));
  }
  const leftGuides: [string, string][] = [
    ["a lone surrogate", `{"1":[{"name":"A\\ud800","start_timestamp":${h(0)},"stop_timestamp":${h(1)}}]}`],
    ["not JSON", `{"1":[{"name":"A"`],
    ["a list at the top", `[1,2,3]`],
  ];
  for (const [name, text] of leftGuides) {
    await play(`left to Node: ${name}`, [
      { set: { name, at: T0, profiles: [{ id: 1, active: true }], rows: [{ profileId: 1, ts: T0 - 60_000, data: text }] } },
      A("window", "/api/v2/epg/window", GZ, { left: true }),
      A("full", "/api/v2/epg", GZ, { left: true }),
    ].map((s) => s as Step));
  }

  // 7. Channel keys: JavaScript's order, and keys given twice (stored text written by hand).
  const oddKeys =
    `{"zeta":[{"name":"First zeta","start_timestamp":${h(0)},"stop_timestamp":${h(1)}}],` +
    `"10":[{"name":"Ten","start_timestamp":${h(0)},"stop_timestamp":${h(1)}}],` +
    `"2":[{"name":"Two","start_timestamp":${h(0)},"stop_timestamp":${h(1)}}],` +
    `"alpha":[],"zeta":[{"name":"Second zeta","start_timestamp":${h(1)},"stop_timestamp":${h(2)}}],` +
    `"__proto__":[{"name":"Proto","start_timestamp":${h(0)},"stop_timestamp":${h(1)}}],` +
    ` "01":[{"name":"Zero one","start_timestamp":${h(0)},"stop_timestamp":${h(1)}}] ,` +
    `"4294967296":[{"name":"Past index","start_timestamp":${h(0)},"stop_timestamp":${h(1)}}],` +
    `"1":[{"name":"One","start_timestamp":${h(0)},"stop_timestamp":${h(1)}}]}`;
  await play("keys in the order JavaScript gives", [
    { set: { name: "hand written keys", at: T0, profiles: [{ id: 1, active: true }], rows: [{ profileId: 1, ts: T0 - 60_000, data: oddKeys }] } },
    A("window", "/api/v2/epg/window", GZ), A("window, plain", "/api/v2/epg/window"), A("full", "/api/v2/epg", GZ),
    A("window, ids", "/api/v2/epg/window?ids=zeta,10,__proto__", GZ), A("window, ids 01", "/api/v2/epg/window?ids=01,1", GZ),
  ]);

  // 8. The edge of the drop rule, in one more guide: ends exactly on the hour / a second later.
  await play("programmes that end at the hour", [
    goodSet("edge", { ...edge, ...{ justin: [prog("Ends on the hour", h(-1), h(0)), prog("A second later", h(-1), h(0) + 1)] } }),
    A("window", "/api/v2/epg/window?hours=1", GZ), A("window at 10:59", "/api/v2/epg/window?hours=1", GZ, { at: Date.UTC(2026, 11, 22, 10, 59, 59) }),
    A("window at 11:00", "/api/v2/epg/window?hours=1", GZ, { at: Date.UTC(2026, 11, 22, 11, 0, 0) }),
  ]);

  // 9. What an admin chose: the guide of another channel, or none (content/guideChoice.ts).
  const own: Data = { "1": run("One", -2, 5), "2": run("Two", 0, 3), "10": run("Ten", 0, 2), "news-a": run("News A", 0, 3), "ÜberTV": run("Über", 0, 2) };
  const list = [...Object.keys(own), "7", "new", "odd\"id"];
  const asks = (): Step[] => [
    A("window", "/api/v2/epg/window", GZ), A("window, plain", "/api/v2/epg/window?hours=2"), A("full", "/api/v2/epg", GZ), A("full, plain", "/api/v2/epg"),
    A("window, ids", "/api/v2/epg/window?ids=1,7,new,10", GZ),
    A("window, 304", "/api/v2/epg/window", { ...GZ, "if-none-match": "TAG:window" }), A("full, 304", "/api/v2/epg", { "if-none-match": "TAG:full" }),
  ];
  const chosen = (name: string, choices: Record<string, string | null>, channels = list): { set: Set } => goodSet(name, own, { channels, choices });
  await play("guides an admin chose", [
    chosen("nothing chosen", {}), A("window before", "/api/v2/epg/window", GZ, { keep: "before" }),
    // Swapped; channels the stored guide does not have; none; one of each kind of id.
    chosen("chosen", { "1": "2", "2": "1", "10": null, "7": "news-a", new: "ÜberTV", 'odd"id': "2" }), ...asks(),
    A("window, the tag from before", "/api/v2/epg/window", { ...GZ, "if-none-match": "KEPT:before" }),
    chosen("gone, itself, one without a guide", { "1": "gone", "2": "2", "news-a": "7" }), ...asks(),
    chosen("all of them none", Object.fromEntries(list.map((id) => [id, null]))), ...asks(),
    { set: { name: "without a profile", at: T0, profiles: [], rows: [{ profileId: null, ts: T0 - 60_000, data: own }], channels: list, choices: { "1": "2" } } }, ...asks(),
  ]);

  const total = scenarios.reduce((n, s) => n + s.steps.filter((x) => (x as { ask?: unknown }).ask).length, 0);
  const file = path.join(here, "guide.json");
  fs.writeFileSync(file, JSON.stringify({ scenarios }) + "\n");
  void sizeCheck;
  console.log(`guide.json: ${total} requests in ${scenarios.length} scenarios, ${fs.statSync(file).size} bytes`);
}

main().then(() => process.exit(0), (e) => { console.error(e); process.exit(1); });
