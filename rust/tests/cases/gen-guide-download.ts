// Writes rust/tests/cases/guide-download.json: the guide download as Node's own functions do it
// (content/epg.ts fetchAndCacheEpg, content/guideWait.ts, services/BackgroundJobService.ts checkAndUpdateEpg,
// infra/storage.ts writeEpgCacheParts) on a temp database, with a provider stand-in at the provider's
// own seam (getEPG answers from a table: a guide, a refusal, "away", "sign-in paused") and a clock of our
// own (rust/tests/cases/provider-stand-in.ts keeps every generator off the network).
//
// Per case: the tables before (channels, genres, stored guides, epg_empty_*, the active profile), every
// question in order with its time (an ask of one channel, a wait between batches), then the tables after:
// the stored guide as its unpacked JSON text (Node's and Rust's gzip bytes differ) and the epg_empty_*
// rows. rust/crates/lists/src/guide_download.rs replays them; a question it asks that Node did not fails the test.
//   - `kept`: channels the provider refused twice. Node keeps only their programmes that are still
//     running or upcoming (the served guide holds a window); Rust keeps every old programme, from the
//     stored row, so the test replaces those channels' texts with the stored row's.
//   - `left`: a case Rust ends differently on purpose (no channels: Node stores an empty guide as fresh,
//     Rust stores nothing).
//   - waits: the real guideWait.ts through a series of refusals; due: the real checkAndUpdateEpg.
// Invented data only. Run: node scripts/in-temp.mjs rust/tests/cases/gen-guide-download.ts
import fs from "fs";
import os from "os";
import path from "path";
import zlib from "zlib";
import { START } from "./provider-stand-in";

const DATA = fs.mkdtempSync(path.join(os.tmpdir(), "pc-gen-guide-download-"));
process.env.SQLITE_DB_PATH = DATA;
process.env.JWT_SECRET = "guide-download-cases-secret-".repeat(2) + Math.random().toString(36).slice(2);
process.env.LOG_LEVEL = "fatal";
for (const name of ["PORTALCAST_FRONT_TOKEN", "PORTALCAST_CONTROL_SOCKET", "PORTALCAST_CONTROL_PORT"]) delete process.env[name];
const here = path.dirname(new URL(import.meta.url).pathname.replace(/^\/([A-Za-z]:)/, "$1"));

// The clock, before anything is loaded.
const RealDate = Date;
let clock = START;
class FakeDate extends RealDate {
  constructor(...args: any[]) { if (args.length === 0) super(clock); else super(...(args as [any])); }
  static now() { return clock; }
}
(globalThis as any).Date = FakeDate;
(performance as any).now = () => clock - START;

// The pause between batches: an odd number, so that no other timer is taken for it. It passes at once
// in the real world and is written down, with the clock moved on.
const BATCH_MS = 777;
const realTimeout = globalThis.setTimeout;
let events: any[] = [];
let begun = START;
let pausing = false;
(globalThis as any).setTimeout = (fn: any, ms?: number, ...rest: any[]) => {
  if (pausing && ms === BATCH_MS) {
    events.push({ wait: ms, at: clock - begun });
    clock += ms;
    return setImmediate(() => fn(...rest));
  }
  return (realTimeout as any)(fn, ms, ...rest);
};
const sleep = (ms: number) => new Promise((r) => realTimeout(r, ms));

const HOUR = 3_600_000;
const MIN = 60_000;
const dateText = (ms: number) => new RealDate(ms).toISOString().replace("T", " ").replace("Z", " +00:00");
const sec = (ms: number) => Math.floor(ms / 1000);

type Ans = { ok: unknown } | "down" | "paused" | { failed: number | null };
interface Scenario {
  name: string;
  profile?: number;
  other?: boolean; // a stored guide of another profile, which must stay
  full?: boolean;
  recheckHours?: number;
  batch?: boolean;
  local?: boolean;
  groups?: string[];
  channels: { id: string; genre?: string }[];
  genres?: { id: string; title: string }[];
  old?: { ageMs: number; data: Record<string, unknown[]>; legacy?: boolean }[];
  empty?: Record<string, [number, number | string]>; // [answers in a row, ms ago | text]
  emptyRaw?: string; // a stored value as it is
  answers?: Record<string, Ans[]>;
  /** What an admin chose: channel -> the channel whose guide it shows, null: none. */
  choices?: Record<string, string | null>;
  /** What an admin chooses ("own": nothing any more) while the refresh is under way: at the `after`th question. */
  during?: { after: number; choices: Record<string, string | null> };
  left?: boolean;
  // The stored guide stays on both sides, but Rust asks again where Node takes the answer.
  differs?: boolean;
}

/** A programme at `from` minutes after the start of the case (in seconds). */
const prog = (name: string, from: number, len = 30, extra: Record<string, unknown> = {}) => ({
  id: `p-${name}`, name, descr: `About ${name}`, start_timestamp: sec(START + from * MIN), stop_timestamp: sec(START + (from + len) * MIN), ...extra,
});
/** In minutes. The clock goes on by days from case to case: a programme so long has not ended in any. */
const YEAR = 365 * 24 * 60;
const guide = (label: string, n = 2, from = 0) => ({ js: Array.from({ length: n }, (_, i) => prog(`${label} ${i}`, from + i * 30)) });
/** A long programme list (the text is deflated in the pieces). */
const longGuide = (label: string) => ({ js: Array.from({ length: 12 }, (_, i) => prog(`${label} ${i}`, i * 30, 30, { descr: "Long text ".repeat(8) })) });

const chans = (ids: string[], genre = "1") => ids.map((id) => ({ id, genre }));
const MIXED = ["7", "12", "3", "zeta-news", "ÜberTV", "😀", "9", "a\"b", "back\\slash", "tab\tid"];

const SCENARIOS: Scenario[] = [
  { name: "all answered, whole-number and text ids", profile: 3, channels: chans(MIXED), answers: { "7": [{ ok: guide("Seven") }], "12": [{ ok: longGuide("Twelve") }], zeta: [], "zeta-news": [{ ok: guide("Zeta", 3) }], "ÜberTV": [{ ok: { js: [prog("Tagesschau – Nachrichten", 0), prog("🎬 Film \"quoted\" \\ back\nnew\tline \u0001 </script>  ", 30)] } }] } },
  { name: "no active profile", channels: chans(["5", "4", "text"]), old: [{ ageMs: HOUR, data: { "5": [prog("Old five", -120, 30)] } }] },
  { name: "odd ids", profile: 2, channels: chans(["0", "007", "4294967294", "4294967295", "-1", "1.5", "10", "2", "1e3"]) },
  { name: "odd answers", profile: 2, channels: chans(["1", "2", "3", "4", "5", "6", "7", "8"]), answers: {
    "2": [{ ok: { js: [] } }], "4": [{ ok: { js: { data: [1] } } }],
    "5": [{ ok: { js: "text guide" } }], "6": [{ ok: { js: [{ id: "x", price: 1.5, big: 12345678901, neg: -2, t: true, n: null, nested: { b: 1, a: [1, { z: 0, y: "é " }] } }] } }],
    "7": [{ ok: null }, { ok: null }] } },
  // A missing or false `js` is a refusal in Rust, an empty answer in Node.
  { name: "answers without a guide: refused, the old guide stays", differs: true, profile: 2, channels: chans(["1", "2", "3", "4"]), old: [{ ageMs: HOUR, data: { "1": [prog("Old one", 0, YEAR)] } }],
    answers: { "1": [{ ok: { js: null } }], "2": [{ ok: {} }], "3": [{ ok: { js: false } }], "4": [{ ok: 5 }] } },
  { name: "nothing but empty answers: the old guide stays", profile: 2, channels: chans(["1", "2", "3"]), old: [{ ageMs: HOUR, data: { "1": [prog("Old one", 0, YEAR)] } }],
    answers: { "1": [{ ok: { js: [] } }], "2": [{ ok: { js: [] } }], "3": [{ ok: { js: [] } }] } },
  { name: "refused once, then answered", profile: 3, channels: chans(["1", "2", "3", "4", "5", "6"]), answers: { "2": [{ failed: 429 }, { ok: guide("Two later") }], "4": ["down", { ok: guide("Four later") }], "5": ["paused", { ok: { js: [] } }] } },
  { name: "refused twice, keeping the old programmes", profile: 3, channels: chans(["1", "2", "3", "4", "5", "6", "7"]),
    old: [{ ageMs: 2 * HOUR, data: { "2": [prog("Ended", -180, 30), prog("Running", -10, 60), prog("Upcoming", 90, 30), prog("Earlier start listed last", 0, 5)], "4": [prog("Four old", 10)], "9": [prog("Not listed", 0)] } }],
    answers: { "2": [{ failed: 500 }, { failed: 500 }], "4": [{ failed: null }, "down"], "6": [{ failed: 429 }, { failed: 429 }] } },
  { name: "refused twice, an old guide in the legacy form", profile: 3, channels: chans(["1", "2", "3", "4", "5"]),
    old: [{ ageMs: HOUR, legacy: true, data: { "3": [prog("Legacy three", 5)], "1": [prog("Legacy one", 5)] } }], answers: { "3": [{ failed: 500 }, { failed: 500 }] } },
  { name: "refused twice with no old guide", profile: 3, channels: chans(["1", "2", "3"]), answers: { "2": [{ failed: 500 }, { failed: 500 }] } },
  { name: "mostly refused, the old guide 2 h old", profile: 3, channels: chans(["1", "2", "3", "4", "5"]), old: [{ ageMs: 2 * HOUR, data: { "1": [prog("Old one", 0)], "2": [prog("Old two", 0)], "3": [prog("Old three", 0)] } }],
    answers: { "1": [{ failed: 429 }, { failed: 429 }], "2": [{ failed: 429 }, { failed: 429 }], "3": [{ failed: 429 }, { failed: 429 }] } },
  { name: "mostly refused, the old guide 8 h old", profile: 3, channels: chans(["1", "2", "3", "4", "5"]), old: [{ ageMs: 8 * HOUR, data: { "1": [prog("Old one", 0)] } }],
    answers: { "1": [{ failed: 429 }, { failed: 429 }], "2": [{ failed: 429 }, { failed: 429 }], "3": [{ failed: 429 }, { failed: 429 }] } },
  { name: "mostly refused, no old guide", profile: 3, channels: chans(["1", "2", "3", "4"]), answers: { "1": [{ failed: 500 }, { failed: 500 }], "2": [{ failed: 500 }, { failed: 500 }], "3": [{ failed: 500 }, { failed: 500 }] } },
  { name: "exactly half refused is not mostly", profile: 3, channels: chans(["1", "2", "3", "4"]), old: [{ ageMs: HOUR, data: { "1": [prog("Old one", 0)] } }], answers: { "1": [{ failed: 500 }, { failed: 500 }], "2": [{ failed: 500 }, { failed: 500 }] } },
  { name: "nobody answered: the guide stays", profile: 3, channels: chans(["1", "2", "3"]), old: [{ ageMs: HOUR, data: { "1": [prog("Old one", 0)] } }], answers: { "1": [{ failed: 500 }], "2": [{ failed: 500 }], "3": [{ failed: 500 }] } },
  { name: "the provider is away", profile: 3, channels: chans(["1", "2", "3", "4"]), old: [{ ageMs: HOUR, data: { "1": [prog("Old one", 0)] } }], answers: { "1": ["down"], "2": ["down"], "3": ["down"], "4": ["down"] } },
  { name: "signing in is paused, one answer", profile: 3, channels: chans(["1", "2", "3", "4"]), old: [{ ageMs: HOUR, data: { "2": [prog("Old two", 0)] } }], answers: { "1": ["paused"], "2": ["paused"], "3": ["paused"] } },
  { name: "the provider is away, no old guide", channels: chans(["1", "2"]), answers: { "1": ["down"], "2": ["down"] } },
  { name: "channels without a guide are skipped", profile: 3, recheckHours: 72, channels: chans(["1", "2", "3", "4", "5", "6"]),
    empty: { "1": [2, HOUR], "2": [1, HOUR], "3": [2, 100 * HOUR], "4": [3, 71 * HOUR], "9": [2, HOUR], "5": [2, -HOUR] },
    answers: { "2": [{ ok: { js: [] } }], "3": [{ ok: guide("Three at last") }], "6": [{ ok: { js: [] } }] } },
  { name: "full asks every channel", profile: 3, full: true, recheckHours: 72, channels: chans(["1", "2", "3"]), empty: { "1": [2, HOUR], "2": [5, HOUR] }, answers: { "1": [{ ok: guide("One back") }] } },
  { name: "no recheck time asks every channel", profile: 3, recheckHours: 0, channels: chans(["1", "2"]), empty: { "1": [2, HOUR] } },
  { name: "empty answers in a row, and refused ones change nothing", profile: 3, channels: chans(["1", "2", "3", "4", "5"]), empty: { "1": [1, HOUR], "2": [2, 100 * HOUR], "3": [2, 100 * HOUR] },
    answers: { "1": [{ ok: { js: [] } }], "2": [{ failed: 500 }, { failed: 500 }], "3": [{ failed: 500 }, { ok: { js: [] } }], "4": [{ ok: { js: [] } }] } },
  { name: "a stored empty state with odd entries", profile: 3, channels: chans(["1", "2", "3"]), emptyRaw: JSON.stringify({ "zz": [2, START], "1": "text", "2": [2, 1.5], "3": [2, START - HOUR] }) },
  { name: "a stored empty state that is not an object", profile: 3, channels: chans(["1"]), emptyRaw: "[1,2]" },
  { name: "a group filter", profile: 3, groups: ["News", "Sport"], channels: [{ id: "1", genre: "10" }, { id: "2", genre: "11" }, { id: "3", genre: "12" }, { id: "4", genre: "99" }, { id: "5" }, { id: "6", genre: "10" }],
    genres: [{ id: "10", title: "News" }, { id: "11", title: "Sport" }, { id: "12", title: "Music" }] },
  { name: "a group filter that matches nothing", profile: 3, groups: ["Nothing"], channels: [{ id: "1", genre: "10" }], genres: [{ id: "10", title: "News" }], left: true },
  { name: "no channels", profile: 3, channels: [], old: [{ ageMs: HOUR, data: { "1": [prog("Old one", 0)] } }], left: true },
  { name: "batches of five, a pause between", profile: 3, batch: true, channels: chans(Array.from({ length: 12 }, (_, i) => String(20 - i))) },
  { name: "a local guide has no pause", profile: 3, batch: true, local: true, channels: chans(["1", "2", "3", "4", "5", "6", "7"]) },
  { name: "exactly five channels, no pause", profile: 3, batch: true, channels: chans(["1", "2", "3", "4", "5"]) },
  { name: "a channel that shows another guide is not asked and keeps its own", profile: 3, full: true, channels: chans(["1", "2", "3", "4", "5", "6"]),
    // 1 and 2 are swapped: both are seen. 3 shows 1's; 4 has none; 5 shows one that is gone.
    choices: { "1": "2", "2": "1", "3": "1", "4": null, "5": "99" },
    old: [{ ageMs: HOUR, data: { "3": [prog("Own three", 0, YEAR)], "4": [prog("Own four", 0, YEAR)], "6": [prog("Old six", 0, YEAR)] } }] },
  { name: "a guide that is shown is asked for past the group filter", profile: 3, groups: ["News"], genres: [{ id: "10", title: "News" }, { id: "11", title: "Sport" }],
    // 3 shows 1's. 5 is not shown itself: nobody needs 4's for it.
    channels: [{ id: "1", genre: "11" }, { id: "2", genre: "10" }, { id: "3", genre: "10" }, { id: "4", genre: "11" }, { id: "5", genre: "11" }], choices: { "3": "1", "5": "4" } },
  { name: "what is chosen while the guide is fetched is asked for at the end", profile: 3, groups: ["News"], genres: [{ id: "10", title: "News" }, { id: "11", title: "Sport" }],
    channels: [{ id: "1", genre: "10" }, { id: "2", genre: "10" }, { id: "3", genre: "10" }, { id: "4", genre: "10" }, { id: "8", genre: "11" }, { id: "9", genre: "11" }],
    // 1 is its own again; 2 and 3 show others from outside the groups, one of which is refused; 4 stays without.
    choices: { "1": null, "4": null }, during: { after: 2, choices: { "1": "own", "2": "8", "3": "9" } },
    old: [{ ageMs: HOUR, data: { "4": [prog("Own four", 0, YEAR)], "9": [prog("Own nine", 0, YEAR)] } }], answers: { "9": [{ failed: 500 }] } },
  { name: "a local guide is asked for all, whatever is shown", profile: 3, local: true, channels: chans(["1", "2"]), choices: { "1": "2", "2": null } },
  { name: "another profile's guide stays", profile: 3, other: true, channels: chans(["1", "2"]) },
];

async function main() {
  const { initDB, sequelize } = await import("../../../src/db");
  await initDB();
  const storage = await import("../../../src/infra/storage");
  const { fetchAndCacheEpg } = await import("../../../src/content/epg");
  const { serverManager } = await import("../../../src/serverManager");
  const { initialConfig } = await import("../../../src/config/server");
  const waitsNode = await import("../../../src/content/guideWait");
  const { backgroundJobService } = await import("../../../src/services/BackgroundJobService");

  const sql = (text: string, replacements: unknown[] = []) => sequelize.query(text, { replacements });
  const rows = async (text: string) => (await sequelize.query(text))[0] as Record<string, any>[];
  const gzipB64 = (text: string) => zlib.gzipSync(Buffer.from(text)).toString("base64");
  const unpack = (data: string) => { try { return zlib.gunzipSync(Buffer.from(data, "base64")).toString(); } catch { return data; } };

  let during: Scenario["during"];
  const choose = async (choices: Record<string, string | null>) => {
    for (const [id, other] of Object.entries(choices)) {
      await sql("DELETE FROM content_overrides WHERE item_key = ?", [`guide_${id}`]);
      if (other !== "own") await sql("INSERT INTO content_overrides (item_key, item_type, hidden, target_category_id, createdAt, updatedAt) VALUES (?, 'guide', 0, ?, ?, ?)", [`guide_${id}`, other, dateText(START), dateText(START)]);
    }
  };
  // What the provider is asked and gives.
  let answers: Record<string, Ans[]> = {};
  let counts: Record<string, number> = {};
  let served: Record<string, unknown[]> = {};
  let idle = true;
  let line: Promise<void> = Promise.resolve();
  const provider: any = {
    localGuide: false,
    isIdle: async () => idle,
    getEPG: async (id: string) => {
      // The portal's queue asks one at a time (services/portalPace.ts): a question waits for the one before,
      // and each answer arrives at its own time.
      const turn = line;
      let release!: () => void;
      line = new Promise<void>((r) => { release = r; });
      await turn;
      try {
        return await answer(id);
      } finally {
        // The next question starts after this answer has been taken in (epg.ts reads the time then).
        setImmediate(release);
      }
    },
  };
  async function answer(id: string): Promise<unknown> {
    {
      events.push({ ask: id, at: clock - begun });
      if (during && events.filter((e) => "ask" in e).length === during.after) await choose(during.choices);
      const list = answers[id];
      const n = counts[id] = (counts[id] ?? -1) + 1;
      const one: Ans = list?.length ? list[Math.min(n, list.length - 1)] : { ok: guide(`Channel ${id}`) };
      clock += 1000;
      (served[id] ??= []).push(typeof one === "string" ? one : "failed" in one ? one : { ok: JSON.stringify(one.ok) });
      if (one === "down") throw Object.assign(new Error("The provider is not answering"), { providerDown: true });
      if (one === "paused") throw Object.assign(new Error("Signing in is paused"), { signInPaused: true });
      if ("failed" in (one as any)) throw Object.assign(new Error("The provider did not answer"), (one as any).failed ? { response: { status: (one as any).failed } } : {});
      return JSON.parse(JSON.stringify((one as any).ok));
    }
  }
  (serverManager as any).getProvider = () => provider;

  async function reset() {
    for (const t of ["channels", "genres", "epg_cache", "config_profiles", "content_overrides"]) await sql(`DELETE FROM ${t}`);
    await sql("DELETE FROM system_config WHERE key LIKE 'epg_empty_%'");
    waitsNode.forgetGuideWaits();
  }

  const tables = async () => ({
    channels: await rows("SELECT * FROM channels ORDER BY rowid"),
    content_overrides: await rows("SELECT * FROM content_overrides ORDER BY rowid"),
    genres: await rows("SELECT * FROM genres ORDER BY rowid"),
    config_profiles: await rows("SELECT * FROM config_profiles ORDER BY id"),
    epg_cache: await rows("SELECT * FROM epg_cache ORDER BY id"),
    system_config: await rows("SELECT * FROM system_config WHERE key LIKE 'epg_empty_%' ORDER BY rowid"),
  });
  const after = async () => ({
    epg_cache: (await rows("SELECT * FROM epg_cache ORDER BY id")).map((r) => ({ timestamp: r.timestamp, profileId: r.profileId, createdAt: r.createdAt, updatedAt: r.updatedAt, guide: unpack(r.data) })),
    system_config: await rows("SELECT key, value, createdAt, updatedAt FROM system_config WHERE key LIKE 'epg_empty_%' ORDER BY rowid"),
  });

  const cases: any[] = [];
  for (const sc of SCENARIOS) {
    clock += 3 * 24 * HOUR;
    await reset();
    const t0 = clock;
    begun = clock;
    const profile = sc.profile;
    if (profile !== undefined) await sql("INSERT INTO config_profiles (id, name, isActive, isEnabled, createdAt, updatedAt) VALUES (?, ?, 1, 1, ?, ?)", [profile, `profile ${profile}`, dateText(t0), dateText(t0)]);
    if (sc.genres) await storage.writeGenres(sc.genres.map((g, i) => ({ id: g.id, title: g.title, number: i, alias: "", censored: 0 })), "channel", profile);
    if (sc.channels.length) {
      await storage.writeChannels(sc.channels.map((c, i) => ({ id: c.id, name: `Channel ${c.id}`, cmd: `ffrt http://s.invalid/${i}`, logo: "", tv_genre_id: c.genre ?? "1", censored: "0", number: i + 1 })), profile);
    }
    for (const o of sc.old ?? []) {
      const text = JSON.stringify(o.data);
      await sql("INSERT INTO epg_cache (timestamp, data, profileId, createdAt, updatedAt) VALUES (?, ?, ?, ?, ?)", [dateText(t0 - o.ageMs), o.legacy ? text : gzipB64(text), profile ?? null, dateText(t0 - o.ageMs), dateText(t0 - o.ageMs)]);
    }
    await choose(sc.choices ?? {});
    if (sc.other) await sql("INSERT INTO epg_cache (timestamp, data, profileId, createdAt, updatedAt) VALUES (?, ?, ?, ?, ?)", [dateText(t0 - HOUR), gzipB64(JSON.stringify({ x: [] })), 77, dateText(t0), dateText(t0)]);
    const key = `epg_empty_${profile ?? "none"}`;
    const value = sc.emptyRaw ?? (sc.empty ? JSON.stringify(Object.fromEntries(Object.entries(sc.empty).map(([id, [n, ago]]) => [id, [n, t0 - (ago as number)]]))) : undefined);
    if (value !== undefined) await sql("INSERT INTO system_config (key, value, createdAt, updatedAt) VALUES (?, ?, ?, ?)", [key, value, dateText(t0 - HOUR), dateText(t0 - HOUR)]);

    process.env.EPG_FETCH_BATCH_DELAY_MS = sc.batch ? String(BATCH_MS) : "0";
    process.env.EPG_EMPTY_RECHECK_HOURS = String(sc.recheckHours ?? 72);
    (initialConfig as any).groups = sc.groups ?? [];
    provider.localGuide = !!sc.local;
    answers = sc.answers ?? {};
    counts = {};
    served = {};
    events = [];
    pausing = true;
    const before = await tables();
    during = sc.during;
    let threw: string | null = null;
    let result: Date | null = null;
    try { result = (await fetchAndCacheEpg({ full: sc.full })).timestamp; } catch (e: any) { threw = String(e?.message ?? e); }
    pausing = false;
    await sleep(40); // the served guide is rebuilt after a refresh
    const done = await after();

    // epg.ts filteredChannels: with a group filter only the channels of those groups count.
    const titleOf = new Map((sc.genres ?? []).map((g) => [g.id, g.title]));
    const shown = new Set(sc.channels.filter((c: any) => !sc.groups?.length || sc.groups.includes(titleOf.get(c.genre) ?? "")).map((c) => c.id));
    // And those whose guide one of them shows.
    const sources = new Set(Object.entries({ ...sc.choices, ...sc.during?.choices }).filter(([id]) => shown.has(id)).map(([, other]) => other));
    const inGroups = sc.channels.filter((c) => shown.has(c.id) || sources.has(c.id));
    const asked = [...new Set(events.filter((e) => "ask" in e).map((e) => e.ask))];
    // Asked at the end, a refused one is not asked again.
    const late = new Set(Object.values(sc.during?.choices ?? {}));
    const twice = asked.filter((id) => events.filter((e) => e.ask === id).length > 1 || (late.has(id) && typeof answers[id]?.[0] === "object" && "failed" in (answers[id][0] as object)));
    // Refused twice: the second answer was a refusal (or an answer Node cannot read: null).
    const second = (id: string) => { const l = answers[id] ?? []; return l.length ? l[Math.min(1, l.length - 1)] : undefined; };
    const bad = (a: Ans | undefined) => a === "down" || a === "paused" || (typeof a === "object" && ("failed" in a || (a as any).ok === null));
    const kept = twice.filter((id) => bad(second(id)));
    const wrote = JSON.stringify(done.epg_cache) !== JSON.stringify((before.epg_cache as any[]).map((r) => ({ timestamp: r.timestamp, profileId: r.profileId, createdAt: r.createdAt, updatedAt: r.updatedAt, guide: unpack(r.data) })));
    if (threw && !sc.left) throw new Error(`${sc.name}: ${threw}`);
    cases.push({
      name: sc.name, differs: !!sc.differs, now: t0, profile: profile ?? null, full: !!sc.full, left: !!sc.left,
      knobs: { batch_delay_ms: sc.batch ? BATCH_MS : 0, recheck_ms: (sc.recheckHours ?? 72) * HOUR, groups: sc.groups ?? [], local: !!sc.local },
      ...(sc.during ? { during: sc.during } : {}),
      answers: served,
      before, events, kept, wrote, threw,
      end: { asked: asked.length, skipped: inGroups.length - asked.length, refused: twice.length },
      returned: result ? result.getTime() : null,
      after: done,
    });
  }

  // ---- the waits: guideWait.ts through a series of refusals ----------------------------------
  const waits: any[] = [];
  {
    const OFFSETS = [0, 1_799_999, 1_800_000, 3_599_999, 3_600_000, 7_199_999, 7_200_000, 10_799_999, 10_800_000, 20_000_000];
    const base = clock + 30 * 24 * HOUR;
    clock = base;
    waitsNode.forgetGuideWaits();
    let at = 0;
    const record = (profile: number | undefined, offsets: number[]) => offsets.map((o) => { clock = base + at + o; return { at: at + o, profile: profile ?? null, over: waitsNode.guideWaitOver(profile) }; });
    const step = (op: string, profile: number | undefined, away?: boolean) => {
      clock = base + at;
      if (op === "refused") waitsNode.guideRefused(profile, !!away);
      else if (op === "empty") waitsNode.guideEmpty(profile);
      else if (op === "refreshed") waitsNode.guideRefreshed(profile);
      else waitsNode.forgetGuideWaits();
      const queries = [...record(profile, OFFSETS), ...record(profile === undefined ? 5 : undefined, [0])];
      waits.push({ op, profile: profile ?? null, away: !!away, at, queries });
      at += 6 * HOUR;
    };
    for (let i = 0; i < 6; i++) step("refused", undefined, false);
    step("refused", undefined, true);
    step("refused", undefined, false);
    step("refused", 5, false);
    step("refused", 5, false);
    step("refreshed", 5);
    step("refused", undefined, false);
    step("refreshed", undefined);
    step("refused", 5, false);
    step("forget", undefined);
    for (let i = 0; i < 13; i++) step("refused", 5, false);
    step("empty", 5);
    step("refused", 5, false);
  }

  // ---- due: BackgroundJobService.checkAndUpdateEpg --------------------------------------------
  const due: any[] = [];
  {
    process.env.EPG_FETCH_BATCH_DELAY_MS = "0";
    (initialConfig as any).groups = [];
    for (const age of [null, 0, HOUR, 6 * HOUR, 6 * HOUR + 1, 7 * HOUR, 11 * HOUR, 12 * HOUR, 12 * HOUR + 1, 30 * HOUR]) {
      for (const waitOver of [true, false]) {
        for (const isIdle of [true, false]) {
          clock += 3 * 24 * HOUR;
          await reset();
          const t0 = clock;
          begun = clock;
          await sql("INSERT INTO config_profiles (id, name, isActive, isEnabled, createdAt, updatedAt) VALUES (4, 'profile 4', 1, 1, ?, ?)", [dateText(t0), dateText(t0)]);
          await storage.writeChannels([{ id: "1", name: "One", cmd: "c", logo: "", tv_genre_id: "1", censored: "0", number: 1 }], 4);
          if (age !== null) await sql("INSERT INTO epg_cache (timestamp, data, profileId, createdAt, updatedAt) VALUES (?, ?, 4, ?, ?)", [dateText(t0 - age), gzipB64(JSON.stringify({ "1": [] })), dateText(t0), dateText(t0)]);
          if (!waitOver) waitsNode.guideRefused(4, false);
          events = [];
          answers = {};
          counts = {};
          idle = isIdle;
          pausing = true;
          await (backgroundJobService as any).checkAndUpdateEpg();
          pausing = false;
          await sleep(40);
          due.push({ age, waitOver, idle: isIdle, started: events.some((e) => "ask" in e) });
        }
      }
    }
    idle = true;
  }

  for (const c of cases) if (!c.left && !c.differs && !c.wrote && c.name !== "nothing but empty answers: the old guide stays" && c.name !== "nobody answered: the guide stays" && c.name !== "the provider is away" && c.name !== "signing in is paused, one answer" && c.name !== "the provider is away, no old guide") throw new Error(`${c.name}: Node stored nothing`);
  const file = path.join(here, "guide-download.json");
  const text = JSON.stringify({ stale_ms: 12 * HOUR, cases, waits, due }) + "\n";
  if (text.length > 400_000) throw new Error(`guide-download.json is ${text.length} bytes`);
  fs.writeFileSync(file, text);
  console.log(`guide-download.json: ${cases.length} cases, ${waits.length} waits, ${due.length} due, ${text.length} bytes`);
}

main().then(() => process.exit(0), (e) => { console.error(e); process.exit(1); });
