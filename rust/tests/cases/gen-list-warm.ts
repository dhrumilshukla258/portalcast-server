// Writes rust/tests/cases/list-warm.json: what Node's real warm-up, catch-up, series info, clean-up and sweep
// (services/xtreamCache.ts, content/metaEnrichment.ts sweepStaleContent) ask of a made-up provider and leave
// in the tables, on a temp database with a set clock. Per case: the rows it starts from, then per step every
// question in its order with its time and answer, and all rows after it. rust/crates/lists/src/list_warm.rs and
// list_catchup.rs must ask the same and leave the same (list_warm_tests.rs, list_catchup_tests.rs). A case with
// `differs` is one where Rust does it otherwise on purpose: it says how, and a test of its own checks both.
// Films and series are warmed one after the other, as Rust does it. Invented data only.
// Run: node scripts/in-temp.mjs rust/tests/cases/gen-list-warm.ts
import fs from "fs";
import os from "os";
import path from "path";
import "./provider-stand-in"; // no network from here on

process.env.JWT_SECRET = "test-secret-for-the-route-parity-cases-only-9876543210";
process.env.SQLITE_DB_PATH = fs.mkdtempSync(path.join(os.tmpdir(), "pc-gen-list-warm-"));
process.env.TZ = "Asia/Kolkata"; // a zone without summer time, half an hour off: a date read as UTC shows
const here = path.dirname(new URL(import.meta.url).pathname.replace(/^\/([A-Za-z]:)/, "$1"));

// ---- the clock: it moves only by the waits between questions, and at once ----
const RealDate = Date;
const START = RealDate.UTC(2026, 11, 22, 10, 0, 0);
const HOUR = 3_600_000;
const DAY = 24 * HOUR;
let clock = START;
class FakeDate extends RealDate {
  constructor(...args: any[]) { if (args.length === 0) super(clock); else super(...(args as [any])); }
  static now() { return clock; }
}
(globalThis as any).Date = FakeDate;
const realTimeout = setTimeout;
const GAPS = [300, 350, 500]; // seasons, the sweep, series
(globalThis as any).setTimeout = (run: any, ms = 0, ...a: any[]) => (GAPS.includes(ms) ? setImmediate(() => { clock += ms; run(...a); }) : realTimeout(run, ms, ...a));
const breathe = () => new Promise<void>((r) => realTimeout(r, 40)); // for what Node does not wait for

// ---- the made-up provider ----
type Item = Record<string, unknown>;
interface Shelf { pages: Item[][]; total?: unknown; noTotal?: boolean; fails?: Record<number, "down" | number | null>; raw?: Record<number, unknown> }
/** By `op:category`, and for the parts of a series `op:*:movieId[:seasonId]`. */
type Portal = Record<string, Shelf>;

const film = (id: number, more: Item = {}): Item => ({ id: String(id), name: `Film ${id}`, screenshot_uri: `/art/${id}.jpg`, year: "2019", added: "2026-05-04 03:02:01", description: "A film.", rating_imdb: "6.1", time: "95", duration: 95, is_series: 0, ...more });
const show = (id: number, more: Item = {}): Item => ({ id: String(id), name: `Show ${id}`, screenshot_uri: `http://art.invalid/${id}.jpg`, year: "2020", added: "2026-05-04 03:02:01", description: "A show.", actors: "A. One, B. Two", is_series: 1, ...more });
const films = (from: number, count: number) => Array.from({ length: count }, (_, i) => film(from + i));
const shows = (from: number, count: number) => Array.from({ length: count }, (_, i) => show(from + i));
const season = (id: number, n: number, more: Item = {}): Item => ({ id: String(id), is_season: true, season_number: String(n), season_name: `Season ${n}`, season_series: "2", date_add: "2026-01-01", ...more });
const episode = (id: number, n: number, more: Item = {}): Item => ({ id: String(id), is_episode: true, series_number: String(n), name: `Part ${n}`, date_add: "2026-01-02", ...more });

type Step =
  | { run: "films" | "series" | "info" | "clean" | "sweep"; portal?: Portal; after?: number }
  | { run: "catch_up"; only?: string[]; gap?: number; portal?: Portal; after?: number }
  | { run: "open"; series: boolean; id: string; portal?: Portal; after?: number };
interface Row { id: string; type: "movie" | "series"; profileId?: number }
interface Case { name: string; differs?: string; slot?: number; genres: Row[]; lists?: Record<string, unknown>; portal: Portal; steps: Step[] }

const both = (ids: string[], profileId = 1): Row[] => ids.map((id) => ({ id, type: "movie", profileId }));
const shelved = (ids: string[], profileId = 1): Row[] => ids.map((id) => ({ id, type: "series", profileId }));
const SPAN = 2 ** 48;

const CASES: Case[] = [
  {
    name: "series among the films: from nothing, and the days after",
    genres: both(["*", "10", "20", "30", "40"]),
    portal: {
      "movies:10": { pages: [[film(1), show(2), film(3)], [film(4), show(5)]] },
      "movies:20": { pages: [films(20, 3)] },
      "movies:30": { pages: [shows(31, 2)] },
      "movies:40": { pages: [] },
      "movies:*:2": { pages: [[show(2), season(201, 1), season(202, 2)]] },
      "movies:*:2:201": { pages: [[episode(2011, 1), episode(2012, 2)], [episode(2013, 3)]] },
      "movies:*:2:202": { pages: [] },
      "series:*:2:202": { pages: [[episode(2021, 1)]] },
      "movies:*:5": { pages: [[{ id: "501", season_name: "Only one" }, { id: "9", is_episode: true, season_number: "4" }]] },
      "movies:*:5:501": { pages: [[{ id: "5011", name: "" }, { id: 5012, series_number: "7x", date_add: "2026-02-02" }]] },
      "movies:*:31": { pages: [[season(311, 2), season(312, 1)]] },
      "movies:*:32": { fails: { 1: 500 }, pages: [] },
    },
    steps: [
      { run: "films" }, { run: "series" }, { run: "clean" }, { run: "info" },
      { run: "films", after: DAY + HOUR }, { run: "series" }, { run: "clean" }, { run: "info" },
      {
        run: "films", after: DAY, portal: {
          "movies:10": { pages: [[film(6), show(7), film(1)], [show(2), film(3), film(4)], [show(5)]] },
          "movies:20": { pages: [films(100, 3), films(110, 3), [film(120), film(20), film(121)], [film(21), film(22)]] },
        },
      },
      { run: "series" },
    ],
  },
  {
    name: "series of their own",
    genres: [...both(["10", "20"]), ...shelved(["50", "51"])],
    lists: { portal_series_source: "native" },
    portal: {
      "movies:10": { pages: [films(1, 3), films(4, 2)] },
      "movies:20": { pages: [[film(9, { is_series: undefined })]] },
      "series:50": { pages: [[show(500, { is_series: undefined }), show(501)], [show(502)]] },
      "series:51": { pages: [[show(510)]] },
    },
    steps: [
      { run: "films" }, { run: "series" }, { run: "clean" },
      { run: "series", after: DAY, portal: { "series:50": { pages: [[show(503), show(500)], [show(501), show(502)]] } } },
      { run: "open", series: true, id: "50", after: DAY + HOUR, portal: { "series:50": { pages: [[show(504), show(503)]] } } },
      { run: "open", series: true, id: "50" },
    ],
  },
  {
    name: "new on page 3, and an error on page 2",
    genres: both(["10", "20", "30"]),
    lists: { series_list_10: [], series_list_20: [], series_list_30: [], vod_streams_10: [{ num: 1, stream_id: 5, name: "Old" }], vod_streams_20: [{ num: 1, stream_id: 6, name: "Old" }] },
    portal: {
      "movies:10": { pages: [films(100, 2), films(102, 2), [film(104), film(5)]] },
      "movies:20": { pages: [films(200, 2), [film(6)]], fails: { 2: "down" } },
      "movies:30": { pages: [films(300, 2), films(302, 2)], fails: { 2: 404 } },
    },
    steps: [{ run: "films" }, { run: "films", after: DAY, portal: { "movies:20": { pages: [films(200, 2), [film(6)]] }, "movies:30": { pages: [films(300, 2), films(302, 2)] } } }],
  },
  {
    name: "titles as providers write them",
    genres: both(["10"]),
    portal: {
      "movies:10": {
        pages: [[
          film(1, { id: 1, name: "Quote \" and \\ and é \u{1F600}", added: "1700000000", rating_imdb: null, year: 0 }),
          film(2, { added: 1700000001, screenshot_uri: "", time: 1700000002 }),
          film(3, { added: undefined, time: "1700000003.9", screenshot_uri: undefined }),
          film(4, { added: "", time: 0, duration: undefined, name: undefined }),
          film(5, { added: "not a day", country: "Nowhere", age: 12, rating_mpaa: "PG", genres_str: "Drama", director: "C. Three", rating_imdb: 7.25 }),
          film(6, { added: "2026-05-04", is_series: "0" }),
          film(7, { added: "2026-05-04T03:02:01.500Z" }),
          film(8, { added: 12345 }),
          show(9, { is_series: "1", added: undefined, time: 1700000004 }),
          show(10, { is_series: true, added: null, rating_imdb: "8", screenshot_uri: "/s.jpg" }),
          film(11, { is_series: null, added: "0000-00-00 00:00:00" }),
          film(12, { id: "12abc", added: "2026-05-04T03:02:01" }),
        ]],
      },
    },
    steps: [{ run: "films" }],
  },
  {
    name: "the same title on two pages",
    differs: "Node stores film 3 twice, and the length of its list then agrees with the total; Rust stores it once and looks again",
    genres: both(["10"]),
    portal: { "movies:10": { pages: [films(1, 3), [film(3), film(4)]], total: 5 } },
    steps: [{ run: "films" }, { run: "catch_up" }],
  },
  {
    name: "a category of films and one of series with the same number",
    differs: "Node takes the films off because the series have a list, and never fills them; Rust keeps the category and fills it",
    genres: [...both(["12"]), ...shelved(["12"])],
    lists: { portal_series_source: "native" },
    portal: { "movies:12": { pages: [], fails: { 1: "down" } }, "series:12": { pages: [[show(5), show(6)]] } },
    steps: [
      { run: "films" }, { run: "series" }, { run: "clean" },
      { run: "films", after: DAY, portal: { "movies:12": { pages: [[film(7), film(5)], [film(6)]] } } }, { run: "series" }, { run: "clean" },
      { run: "films", after: DAY },
    ],
  },
  {
    name: "compared: more, fewer, as many",
    genres: [...both(["10", "20", "30", "40", "50", "60", "70", "80"]), ...shelved(["90", "10"])],
    lists: {
      vod_streams_10: [1, 2].map((n) => ({ num: n, stream_id: n, name: `Film ${n}` })), series_list_10: [{ num: 1, series_id: 3, name: "Show 3" }],
      vod_streams_20: [1, 2, 3, 4].map((n) => ({ num: n, stream_id: 20 + n, name: `Film ${20 + n}` })), series_list_20: [{ num: 1, series_id: 25, name: "Show 25" }, { num: 2, series_id: 26, name: "Show 26" }],
      vod_streams_30: [{ num: 1, stream_id: 31, name: "Film 31" }],
      vod_streams_40: [{ num: 1, stream_id: 41, name: "Film 41" }, { num: 2, stream_id: 42, name: "Film 42" }],
      vod_streams_50: [{ num: 1, stream_id: 51, name: "Film 51" }],
      vod_streams_60: [1, 2, 3, 4, 5].map((n) => ({ num: n, stream_id: 60 + n, name: `Film ${60 + n}` })),
      vod_streams_70: [1, 2, 3].map((n) => ({ num: n, stream_id: 70 + n, name: `Film ${70 + n}` })),
      vod_streams_80: [1, 2, 3].map((n) => ({ num: n, stream_id: 80 + n, name: `Film ${80 + n}` })),
      series_list_90: [{ num: 1, series_id: 91, name: "Show 91" }, { num: 2, series_id: 92, name: "Show 92" }],
    },
    portal: {
      "movies:10": { pages: [[film(7), film(1)], [show(3), show(8)], [film(9), film(2)]] },
      "movies:20": { pages: [[film(27), film(21)], [show(25), film(23)]] },
      "movies:30": { pages: [[film(39)]] },
      "movies:40": { pages: [[film(41)]], total: 0 },
      "movies:50": { pages: [[film(52)]], noTotal: true },
      "movies:60": { pages: [films(61, 2), [], films(63, 2)], total: 4 },
      "movies:70": { pages: [[film(71)], [film(72)]], fails: { 2: "down" } },
      "movies:80": { pages: [[film(81)], [film(82)]], total: "2" },
      "movies:90": { pages: [[show(92)]] },
    },
    steps: [{ run: "catch_up" }, { run: "catch_up", only: ["70", "20"], gap: 350, after: HOUR, portal: { "movies:70": { pages: [[film(71)], [film(72)]] } } }],
  },
  {
    name: "compared: series of their own",
    genres: [...both(["10"]), ...shelved(["50", "51", "52", "53"])],
    lists: {
      portal_series_source: "native",
      vod_streams_10: [{ num: 1, stream_id: 1, name: "Film 1" }],
      series_list_50: [{ num: 4, series_id: 501, name: "Show 501" }],
      series_list_51: [{ num: 1, series_id: 511, name: "Show 511" }, { num: 2, series_id: 512, name: "Show 512" }, { num: 3, series_id: 513, name: "Show 513" }],
      series_list_52: [{ num: 1, series_id: 521, name: "Show 521" }],
      series_list_53: [{ num: 1, series_id: 531, name: "Show 531" }, { num: 2, series_id: 532, name: "Show 532" }, { num: 3, series_id: 533, name: "Show 533" }],
    },
    portal: {
      "movies:10": { pages: [[film(1), film(2)]] },
      "series:50": { pages: [[show(502)], [show(501)]] },
      "series:51": { pages: [[show(514)], [show(512)]] }, // two of three are missing: not at the first look
      "series:52": { pages: [[show(521)]] },
      "series:53": { pages: [[show(531)], []], total: 2 },
    },
    steps: [{ run: "catch_up" }, { run: "catch_up", only: ["51"], after: DAY }],
  },
  {
    name: "another profile's categories, compared",
    slot: 2,
    genres: [...both(["10"], 1), ...both([String(2 * SPAN + 10), String(2 * SPAN + 11)], 2)],
    lists: {
      vod_streams_10: [{ num: 1, stream_id: 1, name: "Film 1" }, { num: 2, stream_id: 2, name: "Film 2" }],
      [`vod_streams_${2 * SPAN + 10}`]: [{ num: 1, stream_id: 2 * SPAN + 1, name: "Film 1" }, { num: 2, stream_id: 2 * SPAN + 2, name: "Film 2" }],
    },
    portal: { "movies:10": { pages: [[film(2)]] }, "movies:11": { pages: [[film(3), show(4)]] } },
    steps: [{ run: "catch_up" }],
  },
  {
    name: "a category opened before the warm-up",
    genres: both(["10", "20", "30", "40"]),
    portal: {
      "movies:10": { pages: [[film(1), show(2)], [film(3)]] },
      "movies:20": { pages: [] },
      "movies:30": { pages: [[film(31)], [film(32)]], fails: { 2: 500 } },
      "movies:40": { pages: [[film(41)]] },
    },
    steps: [
      { run: "open", series: false, id: "10" }, { run: "open", series: true, id: "10" }, { run: "open", series: false, id: "20" },
      { run: "open", series: false, id: "30" }, { run: "open", series: true, id: "40" },
      { run: "open", series: false, id: "10", after: HOUR },
      { run: "open", series: false, id: "10", after: DAY, portal: { "movies:10": { pages: [[film(4), show(5), film(1)]] } } },
      { run: "open", series: true, id: "10", after: DAY },
      { run: "films", after: HOUR }, { run: "clean" },
    ],
  },
  {
    name: "categories that hold nothing",
    genres: [...both(["*", "1", "2", "3", "4", "5"]), ...shelved(["*", "1", "2", "4", "5", "6", "7", "8"])],
    lists: {
      vod_streams_1: [], series_list_1: [{ num: 1, series_id: 11 }],
      series_list_2: [{ num: 1, series_id: 21 }],
      vod_streams_3: [{ num: 1, stream_id: 31 }],
      vod_streams_4: [{ num: 1, stream_id: 41 }], series_list_4: [],
      series_list_6: [{ num: 1, series_id: 61 }, { num: 2, series_id: 62 }],
      series_list_7: [{ num: 1, series_id: 71 }, { num: 2, series_id: 72 }],
      series_list_8: [{ num: 1, series_id: 81 }],
      series_info_21: { episodes: { 1: [{ id: "1" }] }, seasons: [{}] },
      series_info_61: { episodes: { 1: [] }, seasons: [{}] }, series_info_62: { episodes: {}, seasons: [] },
      series_info_71: { episodes: { 1: [] }, seasons: [{}] },
      series_info_81: { episodes: { 1: [], 2: [{ id: "2" }] }, seasons: [{}, {}] },
    },
    portal: {},
    steps: [{ run: "clean" }, { run: "clean" }],
  },
  {
    name: "a few categories a day",
    genres: [...both(["1", "2", "3", "10", "20"]), ...shelved(["3", "4", "100"])],
    lists: {
      vod_streams_1: [{ num: 1, stream_id: 11, name: "Film 11" }, { num: 2, stream_id: 12, name: "Film 12" }],
      vod_streams_20: [{ num: 1, stream_id: 21, name: "Film 21" }, { num: 2, stream_id: 22, name: "Film 22" }],
      vod_streams_3: [{ num: 1, stream_id: 31, name: "Film 31" }], series_list_3: [{ num: 1, series_id: 32, name: "Show 32" }],
      series_list_4: [{ num: 1, series_id: 41, name: "Show 41" }],
    },
    portal: {
      "movies:1": { pages: [[film(12)]] }, "movies:2": { pages: [] }, "movies:3": { pages: [[film(31)]] }, "movies:4": { pages: [[show(41), show(42)]] },
      "movies:10": { pages: [[film(101)]] }, "movies:20": { pages: [[film(21), film(22)]] }, "movies:100": { pages: [], fails: { 1: 403 } },
    },
    steps: [{ run: "sweep" }, { run: "sweep", after: DAY, portal: { "movies:20": { pages: [[film(22)]] } } }, { run: "sweep", after: DAY }],
  },
];

async function main() {
  const { initDB, sequelize } = await import("../../../src/db");
  await initDB();
  const cache = await import("../../../src/services/xtreamCache");
  const { sweepStaleContent } = await import("../../../src/content/metaEnrichment");
  const { serverManager } = await import("../../../src/serverManager");
  const { scopeProvider } = await import("../../../src/providers/profileIds");
  const { setActiveSlot } = await import("../../../src/config/profileSlots");
  const { initialConfig } = await import("../../../src/config/server");
  const storage = await import("../../../src/infra/storage");
  Object.assign(initialConfig, { hostname: "portal.invalid", port: 8080, https: false });
  const q = async (sql: string, replacements: unknown[] = []) => (await sequelize.query(sql, { replacements }))[0] as Record<string, any>[];

  let portal: Portal = {};
  let asks: any[] = [];
  const answer = (op: string, a: any) => {
    const key = [op, a.category, ...(a.movieId === undefined ? [] : [a.movieId]), ...(a.seasonId === undefined ? [] : [a.seasonId])].join(":");
    const shelf = portal[key];
    if (!shelf) return { js: { total_items: 0, data: [] } };
    if (shelf.fails && a.page in shelf.fails) {
      const how = shelf.fails[a.page];
      throw how === "down" ? Object.assign(new Error("away"), { providerDown: true }) : Object.assign(new Error("refused"), how ? { response: { status: how } } : {});
    }
    if (shelf.raw && a.page in shelf.raw) return shelf.raw[a.page];
    const total = shelf.total ?? shelf.pages.reduce((n, page) => n + page.length, 0);
    return { js: { ...(shelf.noTotal ? {} : { total_items: total }), max_page_items: 14, data: shelf.pages[a.page - 1] ?? [] } };
  };
  const inner: any = { getMovies: async (a: any) => answer("movies", a), getSeries: async (a: any) => answer("series", a) };
  const asked = (scoped: any, name: "getMovies" | "getSeries", op: string, begun: () => number) => async (args: any) => {
    const ask: any = { at: clock - begun(), op, args };
    asks.push(ask);
    try {
      const res = await scoped[name](args);
      ask.ok = res;
      return JSON.parse(JSON.stringify(res));
    } catch (e: any) {
      if (e.providerDown) ask.down = true; else ask.failed = e.response?.status ?? null;
      throw e;
    }
  };

  const rows = async () => {
    const lists = await q("SELECT key, value, expiresAt FROM xtream_cache ORDER BY key");
    return {
      genres: await q("SELECT * FROM genres ORDER BY id"),
      episodes: await q("SELECT * FROM episode_index ORDER BY episodeId"),
      lists: await Promise.all(lists.map(async (r) => [r.key, await cache.decodeCacheValue(r.value), r.expiresAt])),
      cursor: (await q("SELECT value FROM system_config WHERE key = 'content_sweep_cursor'"))[0]?.value ?? null,
    };
  };

  const out: any[] = [];
  let questions = 0;
  for (const one of CASES) {
    clock = START;
    const slot = one.slot ?? 0;
    setActiveSlot(slot);
    for (const table of ["genres", "xtream_cache", "episode_index"]) await q(`DELETE FROM ${table}`);
    await q("DELETE FROM system_config WHERE key IN ('content_sweep_cursor', 'content_sweep_doubts')");
    cache.clearXtreamMem();
    cache.invalidateSeriesSourceCache();
    for (const { id, type, profileId } of one.genres) await storage.upsertGenre({ id, title: `Group ${id}`, number: 1, alias: `g${id}`, profileId }, type);
    for (const [key, value] of Object.entries(one.lists ?? {})) await cache.xtreamCache.set(key === "portal_series_source" && slot ? `${key}@${slot}` : key, value);
    // In the order they were stored, which is the order they are gone through.
    const before = { ...(await rows()), genres: await q("SELECT * FROM genres ORDER BY rowid") };
    let begun = clock;
    const scoped: any = scopeProvider(inner, slot);
    (serverManager as any).provider = { getMovies: asked(scoped, "getMovies", "movies", () => begun), getSeries: asked(scoped, "getSeries", "series", () => begun) };
    portal = { ...one.portal };
    const steps: any[] = [];
    for (const { portal: next, ...step } of one.steps) {
      clock += step.after ?? 0;
      begun = clock;
      asks = [];
      Object.assign(portal, next);
      const gone: string[] = [];
      let answered: unknown;
      switch (step.run) {
        case "films": await cache.warmVodCache(); break;
        case "series": await cache.warmSeriesCache(); break;
        case "info": await cache.warmSeriesInfoCache(); break;
        case "clean": await cache.cleanupGenres(); break;
        case "sweep": await sweepStaleContent(); break;
        case "catch_up": await cache.catchupScan({ genreIds: step.only, throttleMs: step.gap, onRemoved: (id, category) => { gone.push(`${id} of ${category}`); } }); break;
        case "open":
          answered = await (step.series ? cache.getOrRefreshSeriesList(step.id) : cache.getOrRefreshVodStreams(step.id)).then((list) => JSON.stringify(list), () => null);
          await breathe();
          break;
      }
      await breathe();
      questions += asks.length;
      const isCatchUp = step.run === "catch_up";
      steps.push({ ...step, begun, asks: asks.map((a) => ({ ...a, ...("ok" in a ? { ok: JSON.stringify(a.ok) } : {}) })), ...(step.run === "open" ? { answered } : {}), ...(isCatchUp ? { gone } : {}), after: await rows() });
    }
    out.push({ name: one.name, ...(one.differs ? { differs: one.differs } : {}), slot, before, steps });
  }
  const file = path.join(here, "list-warm.json");
  fs.writeFileSync(file, JSON.stringify({ iconBase: "http://portal.invalid:8080", cases: out }) + "\n");
  console.log(`list-warm.json: ${out.length} cases, ${questions} questions, ${fs.statSync(file).size} bytes`);
}

main().then(() => process.exit(0), (e) => { console.error(e); process.exit(1); });
