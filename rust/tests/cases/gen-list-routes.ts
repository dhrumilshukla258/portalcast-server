// Writes rust/tests/cases/list-routes.json: what Node's real refresh routes (src/routes/stalkerV2/channels.ts,
// movies.ts, series.ts: refresh-groups, refresh-channels, refresh-movie-groups, refresh-series-groups) answer and
// leave in the tables, with a made-up provider that answers, fails or answers with something odd, on a temp
// database with a set clock. Per case: the rows it starts from, then per step the provider's reply, the status and
// body Node sent, which warm-up it started, and the rows before and after. rust/crates/lists/src/list_routes.rs must give the
// same (its tests replay this file). A step with `rust` is one where Rust answers otherwise on purpose: `differs`
// says why, `rust` is what Rust must give (`same`: the rows stay as they were before the step).
// No network: provider-stand-in.ts blocks it before anything else is loaded; the provider here is a function in
// this process. Invented data only.
// Run: node scripts/in-temp.mjs rust/tests/cases/gen-list-routes.ts
import fs from "fs";
import os from "os";
import path from "path";
import "./provider-stand-in"; // no network from here on, whatever is loaded after it

process.env.JWT_SECRET = "test-secret-for-the-route-parity-cases-only-9876543210";
process.env.SQLITE_DB_PATH = fs.mkdtempSync(path.join(os.tmpdir(), "pc-gen-list-routes-"));
process.env.TZ = "UTC";
const here = path.dirname(new URL(import.meta.url).pathname.replace(/^\/([A-Za-z]:)/, "$1"));

// ---- the clock: it stands still, and moves where a step says so ----
const RealDate = Date;
const START = RealDate.UTC(2026, 11, 22, 10, 0, 0);
const HOUR = 3_600_000;
const AT = "2026-12-22 09:00:00.000 +00:00";
const LATER = "2026-12-23 09:00:00.000 +00:00";
let clock = START;
class FakeDate extends RealDate {
  constructor(...args: any[]) { if (args.length === 0) super(clock); else super(...(args as [any])); }
  static now() { return clock; }
}
(globalThis as any).Date = FakeDate;
const breathe = () => new Promise<void>((r) => setTimeout(r, 40)); // for the warm-up Node does not wait for

// ---- the cases ----
type Row = Record<string, unknown>;
type Reply = { ok: unknown } | { down: true } | { failed: number | null };
type Route = "refresh-groups" | "refresh-channels" | "refresh-movie-groups" | "refresh-series-groups";
type Then = "none" | "films" | "series";
interface Rust { status: number; body?: string; same?: true; then?: Then }
interface Step { route: Route; reply: Reply; after?: number; then: Then; differs?: string; rust?: Rust }
interface Case { name: string; slot?: number; profile: number | null; playCensored?: boolean; genres?: Row[]; channels?: Row[]; lists?: Record<string, string>; steps: Step[] }

const group = (id: string | number, more: Row = {}): Row => ({ id: String(id), title: `Group ${id}`, alias: `group ${id}`, number: String(id), censored: "0", ...more });
const channel = (id: string | number, name: string | null, more: Row = {}): Row => ({ id: String(id), name, number: String(id), cmd: `ffmpeg http://localhost/ch/${id}_`, logo: `${id}.png`, tv_genre_id: "1", censored: "0", ...more });
const genre = (id: string, type: string, profileId: number | null, title = `Old ${id}`): Row => ({ id, title, number: 1, alias: `old ${id}`, censored: 0, type, profileId });
const stored = (id: string, name: string, profileId: number | null): Row => ({ id, name, cmd: `ffmpeg http://localhost/old/${id}_`, logo: "", tv_genre_id: "1", censored: "0", number: 1, profileId });

const OLD_GENRES = [
  genre("1_channel_1", "channel", 1), genre("1_channel_2", "channel", 1), genre("2_channel_9", "channel", 2),
  genre("1_movie_5", "movie", 1), genre("1_series_6", "series", 1),
];
const NONE_ASKED = "the answer was none, an error or odd: Node empties or goes on, Rust keeps what is stored";
const EMPTIED = "Node deletes every stored row of the kind and answers an empty list; Rust refuses an empty list and keeps the rows";

const CASES: Case[] = [
  {
    name: "channel groups: a good answer, twice",
    profile: 1, genres: OLD_GENRES,
    steps: [
      { route: "refresh-groups", reply: { ok: { js: [group(1), group(2, { censored: 1 }), group(3, { censored: "1" }), group(4, { censored: null }), group(5, { censored: undefined }), group(6, { censored: " 1 " }), group(7, { censored: "01" }), group(8, { censored: true }), group(9, { censored: "yes" }), group(10, { censored: 0 }), group(11, { censored: 1.5 }), group(12, { title: "Zoë \"Q\" </x> 日本\u{1F600}", alias: null, number: 7 })] } }, then: "none" },
      { route: "refresh-groups", reply: { ok: { js: [group(1), group(20)] } }, after: HOUR, then: "none" },
    ],
  },
  {
    name: "channel groups: censored ones kept when the setting says so",
    profile: 1, playCensored: true, genres: OLD_GENRES,
    steps: [{ route: "refresh-groups", reply: { ok: { js: [group(1), group(2, { censored: 1 }), { id: "3" }, group(4, { extra: { deep: [1, 2, { a: null }] } })] } }, then: "none" }],
  },
  {
    name: "channel groups: no active profile",
    profile: null, genres: [genre("channel_1", "channel", null), genre("1_channel_2", "channel", 1), genre("movie_5", "movie", null)],
    steps: [{ route: "refresh-groups", reply: { ok: { js: [group(1), group(3)] } }, then: "none" }],
  },
  {
    name: "channel groups: nothing, a failure or something odd",
    profile: 1, genres: OLD_GENRES,
    steps: [
      { route: "refresh-groups", reply: { down: true }, then: "none" },
      { route: "refresh-groups", reply: { failed: 500 }, then: "none" },
      { route: "refresh-groups", reply: { failed: null }, then: "none" },
      { route: "refresh-groups", reply: { ok: null }, then: "none" },
      { route: "refresh-groups", reply: { ok: { js: null } }, then: "none" },
      { route: "refresh-groups", reply: { ok: { js: { data: [] } } }, then: "none" },
      { route: "refresh-groups", reply: { ok: { js: [group(1), null] } }, then: "none" },
      { route: "refresh-groups", reply: { ok: { js: [] } }, then: "none", differs: EMPTIED, rust: { status: 500, same: true } },
      { route: "refresh-groups", reply: { ok: { js: [group(1, { censored: 1 })] } }, then: "none", differs: EMPTIED, rust: { status: 500, same: true } },
      { route: "refresh-groups", reply: { ok: { js: [group(1)] } }, then: "none" },
    ],
  },
  {
    name: "channel groups: a flag Rust does not read as Node does",
    profile: 1, genres: OLD_GENRES,
    steps: [
      { route: "refresh-groups", reply: { ok: { js: [group(1), group(2, { censored: "0x1" })] } }, then: "none", differs: "'0x1' is 1 to JavaScript's loose comparison; Rust refuses a flag in another base, a list or an object", rust: { status: 500, same: true } },
      { route: "refresh-groups", reply: { ok: { js: [group(1), group(2, { censored: [1] })] } }, then: "none", differs: "[1] equals 1 to JavaScript; Rust refuses a flag that is a list or an object", rust: { status: 500, same: true } },
    ],
  },
  {
    name: "channels: a good answer, and the answers that are none",
    profile: 1, genres: OLD_GENRES,
    channels: [stored("1_10", "Old ten", 1), stored("1_11", "Old eleven", 1), stored("2_10", "Other profile", 2), stored("77", "No profile", null)],
    steps: [
      {
        route: "refresh-channels",
        reply: { ok: { js: { data: [channel(10, "BBC One"), channel(12, "Zed TV", { censored: 1 }), channel(13, "ABC", { censored: "1" }), channel(14, null, { logo: null, number: null }), channel(15, "Five", { censored: true }), channel(16, "Six", { censored: null }), channel(17, "Seven", { censored: undefined, number: "7x" }), channel(18, "é \"q\" 日本", { tv_genre_id: 2 }), channel(19, "Nineteen", { censored: 0, extra: [1, 2] })] } } },
        then: "none", differs: "Node answers with the whole channel list, a link for each, unsorted; Rust answers a redirect to GET /api/v2/channels (the list with links, in channel_list.rs)", rust: { status: 302, body: "/api/v2/channels" },
      },
      { route: "refresh-channels", reply: { down: true }, then: "none" },
      { route: "refresh-channels", reply: { failed: 404 }, then: "none" },
      { route: "refresh-channels", reply: { ok: { js: {} } }, then: "none" },
      { route: "refresh-channels", reply: { ok: { js: { data: { 0: channel(1, "x") } } } }, then: "none" },
      { route: "refresh-channels", reply: { ok: { js: { data: [channel(1, "x"), null] } } }, then: "none" },
      { route: "refresh-channels", reply: { ok: { js: { data: [] } } }, then: "none", differs: EMPTIED, rust: { status: 500, same: true } },
      { route: "refresh-channels", reply: { ok: { js: { data: [channel(1, "x", { censored: 1 })] } } }, then: "none", differs: EMPTIED, rust: { status: 500, same: true } },
    ],
  },
  {
    name: "channels: no active profile adds and updates, deletes nothing; censored ones kept when the setting says so",
    profile: null, playCensored: true,
    channels: [stored("1_10", "Old ten", 1), stored("77", "No profile", null), stored("78", "No profile too", null)],
    steps: [{ route: "refresh-channels", reply: { ok: { js: { data: [channel(77, "New name"), channel(79, "Added", { censored: 1 })] } } }, then: "none", differs: "as above", rust: { status: 302, body: "/api/v2/channels" } }],
  },
  {
    name: "channels: a row Rust leaves to be judged",
    profile: 1, channels: [stored("1_10", "Old ten", 1)],
    steps: [
      { route: "refresh-channels", reply: { ok: { js: { data: [channel(1, "a"), channel(2, "b", { number: 1e21 })] } } }, then: "none", differs: "a number past 2^53 (1e21) is Node's to judge; Rust refuses the whole answer", rust: { status: 500, same: true } },
      { route: "refresh-channels", reply: { ok: { js: { data: [channel(1, "a"), channel(2, "b", { name: "bad\u0000nul" })] } } }, then: "none", differs: "text holding a NUL is Node's to judge; Rust refuses the whole answer", rust: { status: 500, same: true } },
    ],
  },
  {
    name: "film groups: a good answer starts the warm-up of the films",
    profile: 1, genres: [...OLD_GENRES, genre("1_movie_7", "movie", 1, "Seven")],
    lists: { vod_cats: JSON.stringify([{ id: "5" }]) },
    steps: [
      { route: "refresh-movie-groups", reply: { ok: { js: [group(5, { title: "Renamed five" }), group(6), group(7, { censored: 1 }), group(8, { censored: "1" })] } }, then: "films" },
      { route: "refresh-movie-groups", reply: { ok: { js: [group(5), group(6)] } }, after: HOUR, then: "films" },
    ],
  },
  {
    name: "film groups: censored ones kept, and no active profile",
    profile: null, playCensored: true, genres: [genre("movie_5", "movie", null), genre("1_movie_5", "movie", 1)],
    lists: { vod_cats: "[]" },
    steps: [{ route: "refresh-movie-groups", reply: { ok: { js: [group(5), group(6, { censored: 1 })] } }, then: "films" }],
  },
  {
    name: "film groups: nothing, a failure or something odd",
    profile: 1, genres: [...OLD_GENRES, genre("1_movie_7", "movie", 1, "Seven")],
    lists: { vod_cats: JSON.stringify([{ id: "5" }]) },
    steps: [
      { route: "refresh-movie-groups", reply: { down: true }, then: "none" },
      { route: "refresh-movie-groups", reply: { failed: 503 }, then: "none" },
      { route: "refresh-movie-groups", reply: { ok: null }, then: "none" },
      { route: "refresh-movie-groups", reply: { ok: { js: [group(1), null] } }, then: "none" },
      { route: "refresh-movie-groups", reply: { ok: { js: [] } }, then: "films", differs: "Node answers an empty list, drops the cached list of categories and warms up; Rust treats an empty answer as none and does nothing", rust: { status: 500, same: true, then: "none" } },
      { route: "refresh-movie-groups", reply: { ok: { js: { data: [group(1)] } } }, then: "films", differs: "a list that is no list: Node takes it as empty and goes on as above; Rust does nothing", rust: { status: 500, same: true, then: "none" } },
      { route: "refresh-movie-groups", reply: { ok: { js: [group(1, { censored: 1 })] } }, then: "films", differs: "every category censored: as an empty list", rust: { status: 500, same: true, then: "none" } },
    ],
  },
  {
    name: "series groups: the portal has series of its own",
    profile: 1, genres: [...OLD_GENRES, genre("1_movie_7", "movie", 1, "Seven")],
    lists: { portal_series_source: JSON.stringify("vod"), series_cats: JSON.stringify([{ id: "6" }]) },
    steps: [
      { route: "refresh-series-groups", reply: { ok: { js: [group(6, { title: "Renamed six" }), group(7), group(8, { censored: 1 })] } }, then: "series" },
      { route: "refresh-series-groups", reply: { ok: { js: [group(6), group(9)] } }, after: HOUR, then: "series" },
    ],
  },
  {
    name: "series groups: another profile's range keeps the mode in its own key",
    slot: 2, profile: 3, genres: [genre("3_series_6", "series", 3), genre("3_movie_7", "movie", 3, "Seven")],
    lists: { portal_series_source: JSON.stringify("vod"), "portal_series_source@2": JSON.stringify("vod") },
    steps: [{ route: "refresh-series-groups", reply: { ok: { js: [group(6), group(7)] } }, then: "series" }],
  },
  {
    name: "series groups: the series are among the films",
    profile: 1, genres: [...OLD_GENRES, genre("1_movie_7", "movie", 1, "Seven"), genre("1_series_8", "series", 1, "Eight")],
    lists: { portal_series_source: JSON.stringify("native"), series_cats: JSON.stringify([{ id: "6" }]) },
    steps: [
      { route: "refresh-series-groups", reply: { ok: { js: [] } }, then: "films" },
      { route: "refresh-series-groups", reply: { ok: { js: [group(6)] } }, after: HOUR, then: "series" },
      { route: "refresh-series-groups", reply: { ok: { js: [] } }, after: HOUR, then: "films" },
    ],
  },
  {
    name: "series groups: no active profile, and a first time",
    profile: null, genres: [genre("movie_7", "movie", null, "Seven"), genre("series_6", "series", null)],
    steps: [{ route: "refresh-series-groups", reply: { ok: { js: [] } }, then: "films" }],
  },
  {
    name: "series groups: a failed question never stores the mode",
    profile: 1, genres: [...OLD_GENRES, genre("1_movie_7", "movie", 1, "Seven")],
    lists: { portal_series_source: JSON.stringify("native"), series_cats: JSON.stringify([{ id: "6" }]) },
    steps: [
      { route: "refresh-series-groups", reply: { down: true }, then: "none" },
      { route: "refresh-series-groups", reply: { failed: 500 }, then: "none" },
      { route: "refresh-series-groups", reply: { failed: null }, then: "none" },
      { route: "refresh-series-groups", reply: { ok: null }, then: "none" },
      { route: "refresh-series-groups", reply: { ok: { js: [group(6), null] } }, then: "none" },
      { route: "refresh-series-groups", reply: { ok: { js: null } }, then: "none" },
      { route: "refresh-series-groups", reply: { ok: { js: { data: [group(1)] } } }, then: "none" },
      { route: "refresh-series-groups", reply: { ok: { js: [group(1, { censored: 1 })] } }, then: "films", differs: "the portal lists series, all censored: Node stores 'vod'; Rust stores nothing", rust: { status: 500, same: true, then: "none" } },
    ],
  },
  {
    name: "series groups: no list, from a portal whose series are not its own or not known to be",
    profile: 1, genres: [genre("1_movie_7", "movie", 1, "Seven"), genre("1_series_6", "series", 1)],
    steps: [
      { route: "refresh-series-groups", reply: { ok: { js: null } }, then: "films" },
      { route: "refresh-series-groups", reply: { ok: { js: [] } }, then: "films" },
      { route: "refresh-series-groups", reply: { ok: { js: null } }, after: HOUR, then: "films" },
    ],
  },
];

async function main() {
  const { initDB, sequelize } = await import("../../../src/db");
  await initDB();
  const Hapi = await import("@hapi/hapi");
  const { channelRoutes } = await import("../../../src/routes/stalkerV2/channels");
  const { movieRoutes } = await import("../../../src/routes/stalkerV2/movies");
  const { seriesRoutes } = await import("../../../src/routes/stalkerV2/series");
  const { initialConfig } = await import("../../../src/config/server");
  const { serverManager } = await import("../../../src/serverManager");
  const { setActiveSlot } = await import("../../../src/config/profileSlots");
  const cache = await import("../../../src/services/xtreamCache");
  const { ConfigProfile } = await import("../../../src/models/ConfigProfile");
  const { Genre } = await import("../../../src/models/Genre");

  const PATHS = ["refresh-groups", "refresh-channels", "refresh-movie-groups", "refresh-series-groups"].map((r) => `/api/v2/${r}`);
  const server = Hapi.server();
  server.route([...channelRoutes, ...movieRoutes, ...seriesRoutes].filter((r) => r.method === "GET" && PATHS.includes(r.path)));
  const q = async (sql: string, replacements: unknown[] = []) => (await sequelize.query(sql, { replacements }))[0] as Record<string, any>[];

  // The provider: it answers what the step says, and notes which lists the warm-up that follows asks for.
  let reply: Reply = { down: true };
  let asked: string[] = [];
  const give = async () => {
    if ("ok" in reply) return JSON.parse(JSON.stringify(reply.ok));
    throw "down" in reply ? Object.assign(new Error("away"), { providerDown: true }) : Object.assign(new Error("refused"), reply.failed ? { response: { status: reply.failed } } : {});
  };
  const warm = (op: string) => async () => { asked.push(op); throw Object.assign(new Error("away"), { providerDown: true }); };
  (serverManager as any).provider = { getChannelGroups: give, getChannels: give, getMoviesGroups: give, getSeriesGroups: give, getMovies: warm("movies"), getSeries: warm("series") };

  const rows = async () => {
    const lists = await q("SELECT key, value, expiresAt FROM xtream_cache ORDER BY key");
    return {
      genres: await q("SELECT * FROM genres ORDER BY id"),
      channels: await q("SELECT * FROM channels ORDER BY id"),
      lists: await Promise.all(lists.map(async (r) => [r.key, await cache.decodeCacheValue(r.value), r.expiresAt])),
    };
  };
  const insert = async (table: string, row: Row) => {
    const full = { ...row, createdAt: AT, updatedAt: AT };
    const names = Object.keys(full);
    await q(`INSERT INTO ${table} (${names.join(", ")}) VALUES (${names.map(() => "?").join(", ")})`, names.map((n) => full[n]));
  };

  const out: any[] = [];
  let steps = 0;
  for (const one of CASES) {
    clock = START;
    setActiveSlot(one.slot ?? 0);
    for (const table of ["genres", "channels", "xtream_cache", "config_profiles"]) await q(`DELETE FROM ${table}`);
    for (const id of [1, 2, 3]) await q("INSERT INTO config_profiles (id, name, isActive, config, createdAt, updatedAt) VALUES (?, ?, ?, '{}', ?, ?)", [id, `P${id}`, one.profile === id ? 1 : 0, AT, AT]);
    await ConfigProfile.update({ name: "touch" }, { where: { id: 99 } }); // clears the active-profile memo
    for (const g of one.genres ?? []) await insert("genres", g);
    await Genre.update({ title: "touch" }, { where: { id: "none" } }); // clears the genres memo
    for (const c of one.channels ?? []) await insert("channels", c);
    for (const [key, text] of Object.entries(one.lists ?? {})) await q("INSERT INTO xtream_cache (key, value, expiresAt) VALUES (?, ?, ?)", [key, text, LATER]);
    cache.clearXtreamMem();
    cache.invalidateSeriesSourceCache();
    Object.assign(initialConfig, { playCensored: one.playCensored ?? false, groups: [], providerType: "stalker" });
    const before = await rows();

    const done: any[] = [];
    for (const step of one.steps) {
      clock += step.after ?? 0;
      reply = step.reply;
      asked = [];
      await ConfigProfile.update({ name: "touch" }, { where: { id: 99 } });
      await Genre.update({ title: "touch" }, { where: { id: "none" } });
      const start = await rows();
      const res = await server.inject({ method: "GET", url: `/api/v2/${step.route}`, headers: { host: "tv.example.invalid:3000" } });
      const settled = await rows();
      await breathe();
      const after = await rows();
      if (JSON.stringify(settled) !== JSON.stringify(after)) throw new Error(`${one.name} / ${step.route}: the warm-up that follows changed rows; make the provider's answer end it`);
      const then: Then = asked[0] === "movies" ? "films" : asked[0] === "series" ? "series" : "none";
      if (then !== step.then) throw new Error(`${one.name} / ${step.route}: expected the warm-up of ${step.then}, Node started ${then} (asked ${JSON.stringify(asked)})`);
      steps++;
      const isChannels = step.route === "refresh-channels" && res.statusCode === 200;
      done.push({
        route: step.route, reply: "ok" in step.reply ? { ok: JSON.stringify(step.reply.ok) } : step.reply, at: clock,
        status: res.statusCode, body: isChannels ? null : res.payload, then,
        ...(isChannels ? { channels_sent: JSON.parse(res.payload).length } : {}),
        ...(step.differs ? { differs: step.differs, rust: step.rust } : {}), start, after,
      });
    }
    out.push({ name: one.name, slot: one.slot ?? 0, profile: one.profile, playCensored: one.playCensored ?? false, before, steps: done });
  }
  const file = path.join(here, "list-routes.json");
  fs.writeFileSync(file, JSON.stringify({ cases: out }) + "\n");
  console.log(`list-routes.json: ${out.length} cases, ${steps} steps, ${fs.statSync(file).size} bytes`);
}

main().then(() => process.exit(0), (e) => { console.error(e); process.exit(1); });
