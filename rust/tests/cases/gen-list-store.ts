// Writes rust/tests/cases/list-store.json: the list store as Node's real functions keep it
// (services/xtreamCache.ts set/delete/getWithStaleness, infra/storage.ts writeGenres/upsertGenres/
// upsertGenre/deleteGenre/readGenres/writeChannels, content/episodeIndex.ts rememberEpisode) on a
// temp database with the catalog change log on and a set clock. After each step: every row of the
// tables the functions touch (list text decoded, with whether it is stored packed), and the change
// log. rust/crates/net/src/list_store.rs must give the same rows; its packed bytes differ from Node's, so the
// text is compared, not the bytes. `same` marks a write that left the stored value as it was.
// `left` marks a step Rust refuses on purpose (an empty list, which Node would take as "delete
// everything"): those come last, since Node's rows are no longer Rust's after them.
// Invented data only.
// Run: node scripts/in-temp.mjs rust/tests/cases/gen-list-store.ts
import fs from "fs";
import os from "os";
import path from "path";
import zlib from "zlib";

process.env.JWT_SECRET = "test-secret-for-the-route-parity-cases-only-9876543210";
process.env.SQLITE_DB_PATH = fs.mkdtempSync(path.join(os.tmpdir(), "pc-gen-list-store-"));
const here = path.dirname(new URL(import.meta.url).pathname.replace(/^\/([A-Za-z]:)/, "$1"));

// The clock, before anything is loaded: Sequelize's timestamps and the 24 hours read it.
const RealDate = Date;
const START = RealDate.UTC(2026, 11, 22, 10, 0, 0);
let clock = START;
class FakeDate extends RealDate {
  constructor(...args: any[]) { if (args.length === 0) super(clock); else super(...(args as [any])); }
  static now() { return clock; }
}
(globalThis as any).Date = FakeDate;

const HOUR = 3_600_000;
const TABLES = ["channels", "genres", "episode_index"];

type Op =
  | { kind: "set"; key: string; json: string }
  | { kind: "remove"; key: string }
  | { kind: "read"; key: string }
  | { kind: "seed"; key: string; text: string; packed: boolean; expiresAt: string }
  | { kind: "write_genres"; type: string; profile?: number; rows: unknown[] }
  | { kind: "add_genres"; type: string; profile?: number; rows: unknown[] }
  | { kind: "upsert_genre"; type: string; genre: Record<string, unknown> }
  | { kind: "drop_genre"; type: string; genre: Record<string, unknown> }
  | { kind: "genres"; type: string; profile?: number }
  | { kind: "write_channels"; profile?: number; rows: unknown[] }
  | { kind: "remember"; rows: [number, number, number][] };
interface Step { name: string; after?: number; left?: boolean; op: Op }

/** A JSON text of exactly `units` UTF-16 units: a string value, ASCII or made of 2-unit characters. */
const textOf = (units: number, wide = false) => {
  const inner = units - 2;
  if (!wide) return JSON.stringify("a".repeat(inner));
  const pairs = Math.floor(inner / 2);
  return JSON.stringify("\u{1F600}".repeat(pairs) + "b".repeat(inner - pairs * 2));
};
const list = (n: number, tag: string) => JSON.stringify(Array.from({ length: n }, (_, i) => ({ id: String(i), name: `${tag} ${i} é`, n: i })));
const BIG = list(80, "Movie");
const BIG2 = BIG.replace("Movie 3 ", "Movie three ");

const cats = (n: number) => Array.from({ length: n }, (_, i) => ({ id: String(i + 1), title: `Group ${i + 1}`, number: i + 1, alias: `g${i + 1}`, censored: i % 2 }));

const STEPS: Step[] = [
  // Plain and packed values, each written twice.
  { name: "a small value is plain", op: { kind: "set", key: "vod_cats", json: JSON.stringify([{ id: "1", name: "Action" }]) } },
  { name: "the same small value again", after: HOUR, op: { kind: "set", key: "vod_cats", json: JSON.stringify([{ id: "1", name: "Action" }]) } },
  { name: "a changed small value", after: HOUR, op: { kind: "set", key: "vod_cats", json: JSON.stringify([{ id: "1", name: "Action 2" }]) } },
  { name: "a big list is packed", op: { kind: "set", key: "vod_streams_1", json: BIG } },
  { name: "the same big list again", after: HOUR, op: { kind: "set", key: "vod_streams_1", json: BIG } },
  { name: "the same big list a third time", after: HOUR, op: { kind: "set", key: "vod_streams_1", json: BIG } },
  { name: "a big list with one change", after: HOUR, op: { kind: "set", key: "vod_streams_1", json: BIG2 } },
  { name: "a series list, packed", op: { kind: "set", key: "series_list_9", json: list(90, "Show") } },
  { name: "the same series list", after: 1, op: { kind: "set", key: "series_list_9", json: list(90, "Show") } },
  { name: "2047 units stay plain", op: { kind: "set", key: "edge_2047", json: textOf(2047) } },
  { name: "2048 units are packed", op: { kind: "set", key: "edge_2048", json: textOf(2048) } },
  { name: "2047 units of 2-unit characters stay plain", op: { kind: "set", key: "edge_wide_2047", json: textOf(2047, true) } },
  { name: "2048 units of 2-unit characters are packed", op: { kind: "set", key: "edge_wide_2048", json: textOf(2048, true) } },
  { name: "2048 units packed, again", after: 1, op: { kind: "set", key: "edge_wide_2048", json: textOf(2048, true) } },
  { name: "text with line separators, quotes and a lone-looking escape", op: { kind: "set", key: "odd_text", json: JSON.stringify({ a: "x y ", b: "\"q\"", c: "\\ud800" }) } },
  { name: "null is a value", op: { kind: "set", key: "null_value", json: "null" } },
  // An older plain row over 2 KB, from before values were packed: written again it is packed (a change).
  { name: "seed: an old plain value over 2 KB", op: { kind: "seed", key: "vod_streams_2", text: BIG, packed: false, expiresAt: "2026-12-22 08:00:00.000 +00:00" } },
  { name: "the old plain value written again", op: { kind: "set", key: "vod_streams_2", json: BIG } },
  { name: "seed: a packed value for a plain-sized text", op: { kind: "seed", key: "vod_streams_3", text: "[1,2]", packed: true, expiresAt: "2026-12-22 08:00:00.000 +00:00" } },
  { name: "the small text written again", op: { kind: "set", key: "vod_streams_3", json: "[1,2]" } },
  // Reads, fresh and past their time.
  { name: "read: fresh", op: { kind: "read", key: "vod_cats" } },
  { name: "read: packed", op: { kind: "read", key: "vod_streams_1" } },
  { name: "read: missing", op: { kind: "read", key: "nothing_here" } },
  { name: "read: expired", after: 26 * HOUR, op: { kind: "read", key: "vod_cats" } },
  { name: "read: expired and packed", op: { kind: "read", key: "vod_streams_1" } },
  { name: "remove a list", op: { kind: "remove", key: "vod_cats" } },
  { name: "remove it again", op: { kind: "remove", key: "vod_cats" } },
  { name: "read: removed", op: { kind: "read", key: "vod_cats" } },
  // Genres.
  { name: "genres without a profile", op: { kind: "write_genres", type: "movie", rows: cats(4) } },
  { name: "genres of a profile", op: { kind: "write_genres", type: "movie", profile: 3, rows: cats(3) } },
  { name: "genres of another type", op: { kind: "write_genres", type: "series", profile: 3, rows: cats(2) } },
  { name: "genres of another profile", op: { kind: "write_genres", type: "movie", profile: 12, rows: cats(2) } },
  { name: "read: all profiles", op: { kind: "genres", type: "movie" } },
  { name: "read: one profile", op: { kind: "genres", type: "movie", profile: 3 } },
  { name: "read: a profile without genres", op: { kind: "genres", type: "movie", profile: 99 } },
  { name: "a profile's genres replaced, the others stay", after: 1000, op: { kind: "write_genres", type: "movie", profile: 3, rows: cats(2).map((g) => ({ ...g, title: `${g.title} v2` })) } },
  {
    name: "odd genre fields",
    op: {
      kind: "write_genres", type: "channel", rows: [
        { id: 7, title: "Number id", number: "5", alias: null, censored: "1" },
        { title: "No id" },
        { id: null, title: "Null id", number: null },
        { id: "movie_x", title: "An id that holds the type" },
        { id: "12_channel_y", title: "An id that holds a profile" },
        { id: "dup", title: "First" },
        { id: "dup", title: "Second", extra: { not: "a column" } },
        { id: "t", title: 42, number: 2.0, alias: 7, censored: true },
        { id: "u", title: "Title \"with\" 'quotes' é \u{1F600}", number: 1.5, censored: false },
      ],
    },
  },
  { name: "read: ids that hold a type", op: { kind: "genres", type: "channel" } },
  { name: "ids that hold a type, with a profile", op: { kind: "write_genres", type: "channel", profile: 4, rows: [{ id: "channel_z", title: "Z" }, { id: "5_channel_w", title: "W" }] } },
  { name: "read: that profile", op: { kind: "genres", type: "channel", profile: 4 } },
  { name: "profile 0 is a profile", op: { kind: "write_genres", type: "channel", profile: 0, rows: [{ id: "a", title: "Zero" }] } },
  { name: "read: profile 0", op: { kind: "genres", type: "channel", profile: 0 } },
  { name: "add genres: new and known", after: 1000, op: { kind: "add_genres", type: "movie", profile: 3, rows: [{ id: "1", title: "Group 1 again", number: 9 }, { id: "50", title: "New" }, { id: "50", title: "New twice", alias: "n" }] } },
  { name: "add genres without a profile", op: { kind: "add_genres", type: "series", rows: [{ id: "8", title: "Eight", number: 8, censored: 1 }] } },
  { name: "upsert one genre, new", op: { kind: "upsert_genre", type: "series", genre: { id: "30", title: "Thirty" } } },
  { name: "upsert one genre, known, with a profile", after: 1000, op: { kind: "upsert_genre", type: "movie", genre: { id: "1", title: "One again", number: null, alias: "x", censored: 1, profileId: 3 } } },
  { name: "drop a genre with a profile", op: { kind: "drop_genre", type: "movie", genre: { id: "2", profileId: 3 } } },
  { name: "drop a genre without a profile", op: { kind: "drop_genre", type: "movie", genre: { id: "1" } } },
  { name: "drop a genre that is not there", op: { kind: "drop_genre", type: "movie", genre: { id: "404" } } },
  // Channels.
  { name: "channels of a profile", op: { kind: "write_channels", profile: 2, rows: Array.from({ length: 5 }, (_, i) => ({ id: String(100 + i), name: `Channel ${i}`, cmd: `ffrt http://s.invalid/${i}`, logo: i % 2 ? "" : "http://l.invalid/a.png", tv_genre_id: String(i % 2), censored: i % 3 === 0 ? "1" : "0", number: i + 1 })) } },
  { name: "channels of the same profile replaced", after: 1000, op: { kind: "write_channels", profile: 2, rows: [{ id: "101", name: "Channel 1b", cmd: "x", tv_genre_id: "1", censored: 0, number: "7" }, { id: 555, name: "Numeric id" }] } },
  { name: "channels without a profile: no delete", op: { kind: "write_channels", rows: [{ id: "1", name: "Plain one", cmd: "c", logo: null, tv_genre_id: "3", censored: 0, number: 1, profileId: 77 }, { id: "2", name: "Plain two" }] } },
  { name: "channels without a profile again: updates", after: 1000, op: { kind: "write_channels", rows: [{ id: "1", name: "Plain one b", cmd: "c2", tv_genre_id: "4" }] } },
  { name: "channels of another profile", op: { kind: "write_channels", profile: 5, rows: [{ id: "1", name: "Five one", cmd: "", number: 0.5 }] } },
  // Episodes.
  { name: "episodes", op: { kind: "remember", rows: [[1001, 50, 1], [1002, 50, 2], [1003, 51, 1]] } },
  { name: "episodes again: replaced and new", op: { kind: "remember", rows: [[1002, 52, 9], [1004, 51, 2], [1002, 50, 3]] } },
  { name: "an episode number of 0", op: { kind: "remember", rows: [[1005, 53, 0]] } },
  // Refused on purpose, last.
  { name: "an empty list of genres", left: true, op: { kind: "write_genres", type: "movie", profile: 3, rows: [] } },
  { name: "an empty list of channels", left: true, op: { kind: "write_channels", profile: 2, rows: [] } },
];

async function main() {
  const { initDB, sequelize } = await import("../../../src/db");
  await initDB();
  const { setChangeCapture } = await import("../../../src/content/catalog/changes");
  await setChangeCapture(sequelize, true);
  const { xtreamCache, decodeCacheValue, encodeCacheValue, clearXtreamMem } = await import("../../../src/services/xtreamCache");
  const storage = await import("../../../src/infra/storage");
  const { rememberEpisode } = await import("../../../src/content/episodeIndex");
  const q = async (sql: string, replacements: unknown[] = []) => (await sequelize.query(sql, { replacements }))[0] as Record<string, any>[];
  const stamp = (ms: number) => new RealDate(ms).toISOString().replace("T", " ").replace("Z", " +00:00");

  // The tables as the next step starts from them.
  const dump = async () => {
    const tables: Record<string, unknown> = {};
    for (const t of TABLES) tables[t] = await q(`SELECT * FROM \`${t}\` ORDER BY rowid`);
    const cache = await q("SELECT key, value, expiresAt FROM xtream_cache ORDER BY rowid");
    // Texts are compared by their FNV-1a hash over the UTF-8 bytes and their length in bytes (the file stays small).
    tables.xtream_cache = await Promise.all(cache.map(async (r) => {
      const bytes = Buffer.from(await decodeCacheValue(r.value), "utf8");
      let hash = 0x811c9dc5;
      for (const b of bytes) hash = Math.imul(hash ^ b, 0x01000193) >>> 0;
      return { key: r.key, bytes: bytes.length, hash, packed: Buffer.isBuffer(r.value), expiresAt: r.expiresAt };
    }));
    tables.catalog_changes = await q("SELECT seq, tbl, key FROM catalog_changes ORDER BY seq");
    return tables;
  };
  const rawValue = async (key: string) => (await q("SELECT value FROM xtream_cache WHERE key = ?", [key]))[0]?.value as string | Buffer | undefined;
  const same = (a: string | Buffer | undefined, b: string | Buffer | undefined) =>
    a !== undefined && b !== undefined && (Buffer.isBuffer(a) ? Buffer.isBuffer(b) && a.equals(b) : a === b);

  const triggers = (await q("SELECT sql FROM sqlite_master WHERE type = 'trigger' AND tbl_name IN ('genres', 'xtream_cache') ORDER BY name")).map((r) => r.sql);
  const changesTable = (await q("SELECT sql FROM sqlite_master WHERE type = 'table' AND name = 'catalog_changes'"))[0].sql;

  const cases: unknown[] = [];
  for (const s of STEPS) {
    clock += 1000 + (s.after ?? 0);
    const op = s.op;
    const out: Record<string, unknown> = {};
    switch (op.kind) {
      case "set": {
        const before = await rawValue(op.key);
        await xtreamCache.set(op.key, JSON.parse(op.json));
        out.same = same(before, await rawValue(op.key));
        break;
      }
      case "remove": {
        const had = (await q("SELECT 1 AS x FROM xtream_cache WHERE key = ?", [op.key])).length > 0;
        await xtreamCache.delete(op.key);
        out.existed = had;
        break;
      }
      case "seed": {
        const value = op.packed ? await encodeCacheValue("x".repeat(2048)) : op.text;
        const stored = op.packed ? zlib.deflateSync(Buffer.from(op.text, "utf8"), { level: 6 }) : value;
        await sequelize.query("INSERT INTO xtream_cache (key, value, expiresAt) VALUES (?, ?, ?)", { replacements: [op.key, stored, op.expiresAt] });
        break;
      }
      case "read": {
        clearXtreamMem();
        const got = await xtreamCache.getWithStaleness<unknown>(op.key);
        out.value = got.value === undefined ? null : JSON.stringify(got.value);
        out.stale = got.isStale;
        break;
      }
      case "write_genres": await storage.writeGenres(op.rows, op.type as any, op.profile); break;
      case "add_genres": await storage.upsertGenres(op.rows, op.type as any, op.profile); break;
      case "upsert_genre": await storage.upsertGenre(op.genre, op.type as any); break;
      case "drop_genre": await storage.deleteGenre(op.genre, op.type as any); break;
      case "genres": {
        const rows = await storage.readGenres(op.type as any, op.profile);
        out.rows = rows.map((g) => ({ id: g.id, title: g.title, number: g.number, alias: g.alias, censored: g.censored, type: g.type, profileId: g.profileId, createdAt: stamp(new RealDate(g.createdAt).getTime()), updatedAt: stamp(new RealDate(g.updatedAt).getTime()) }));
        break;
      }
      case "write_channels": await storage.writeChannels(op.rows, op.profile); break;
      case "remember":
        for (const [e, series, num] of op.rows) rememberEpisode(e, series, num);
        await new Promise((r) => setTimeout(r, 80));
        break;
    }
    cases.push({ name: s.name, now: clock, left: s.left ?? false, op, ...out, after: await dump() });
  }
  if (!cases.some((c: any) => c.same === true) || !cases.some((c: any) => c.same === false)) throw new Error("no same/changed write recorded");
  const file = path.join(here, "list-store.json");
  fs.writeFileSync(file, JSON.stringify({ triggers, changesTable, cases }) + "\n");
  console.log(`list-store.json: ${cases.length} cases, ${fs.statSync(file).size} bytes`);
}

main().then(() => process.exit(0), (e) => { console.error(e); process.exit(1); });
