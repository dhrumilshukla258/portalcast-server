// Writes rust/tests/cases/catalog-search.json and the snapshot file it reads
// (rust/tests/cases/catalog/search-<version>.bin): what Node's ranked title search gives
// (src/content/catalog/views.ts AllView.searchPositions) over a catalog of about 400 movie titles in
// 3 categories (one of them hidden) and one series category: the raw position -> snapshot entry
// table of each "*" view, and for each query the raw positions in Node's order. Queries Rust leaves
// to Node (nothing to match on) carry `node: true`. Further views have lists
// written after the snapshot was built (Node's "extra" entries, a negative raw ref: item -1 - ref of
// the changed lists in order, recorded as `changed` list texts; a list the snapshot lacks among
// them); one has a changed title that is not ASCII (`nonAscii`: Rust leaves every query to Node).
// rust/crates/catalog/src/catalog_search.rs must give the same positions, or None for the `node` ones.
// Run: node scripts/in-temp.mjs rust/tests/cases/gen-catalog-search.ts
import fs from "fs";
import os from "os";
import path from "path";
import { normalizeText } from "../../../src/content/searchIndex";

process.env.SQLITE_DB_PATH = fs.mkdtempSync(path.join(os.tmpdir(), "pc-gen-catalog-search-"));
const here = path.dirname(new URL(import.meta.url).pathname.replace(/^\/([A-Za-z]:)/, "$1"));

const AT = "2026-12-15 10:00:00.000 +00:00";
const movie = (id: number, name: string, cat: string, extra: Record<string, unknown> = {}) => ({ num: id, name, stream_type: "movie", stream_id: id, stream_icon: `http://portal.invalid/${id}.jpg`, rating: "7.1", added: "1700000000", category_id: cat, ...extra });
const show = (id: number, name: string, extra: Record<string, unknown> = {}) => ({ num: id, name, series_id: id, cover: `http://portal.invalid/s${id}.jpg`, ...extra });

// Seeded generator (mulberry32): the same catalog every run.
function rng(seed: number) {
  return () => {
    seed = (seed + 0x6d2b79f5) | 0;
    let t = Math.imul(seed ^ (seed >>> 15), 1 | seed);
    t = (t + Math.imul(t ^ (t >>> 7), 61 | t)) ^ t;
    return ((t ^ (t >>> 14)) >>> 0) / 4294967296;
  };
}
const WORDS = ["dragon", "shadow", "midnight", "galaxy", "captain", "harvest", "winter", "kingdom", "silent", "river", "legend", "ocean", "garden", "thunder", "mirror", "island", "forest", "desert", "empire", "hunter",
  "angel", "crimson", "iron", "silver", "golden", "storm", "echo", "phantom", "voyage", "secret", "last", "first", "dark", "bright", "lost", "wild", "frozen", "burning", "hidden", "broken",
  "night", "day", "road", "city", "bridge", "castle", "mountain", "valley", "star", "moon", "sun", "fire", "ice", "wind", "stone", "glass", "paper", "blue", "red", "green", "of", "the", "and", "a"];
const rand = rng(20261215);
const pick = <T,>(a: T[]) => a[Math.floor(rand() * a.length)];
const title = () => {
  const n = 2 + Math.floor(rand() * 3);
  return Array.from({ length: n }, () => pick(WORDS)).map((w, i) => (i === 0 || rand() < 0.5 ? w[0].toUpperCase() + w.slice(1) : w)).join(" ");
};
const yearOf = () => {
  const r = rand();
  if (r < 0.45) return {};
  const y = String(1985 + Math.floor(rand() * 40));
  return { year: r < 0.55 ? `${y}-01-01` : y };
};

const LISTS: Record<string, unknown[]> = {};
// Category 10 (visible): hand-written titles first, then generated ones.
const hand10 = [
  movie(1, "Spider-Man", "10", { year: "2002" }), movie(2, "Spider-Man: Homecoming", "10", { year: "2017" }), movie(3, "Spider Man", "10"),
  movie(4, "Batman: The Dark Knight", "10", { year: "2008" }), movie(5, "Batman Begins", "10", { year: "2005" }), movie(6, "The Dark Knight Rises", "10"),
  movie(7, "The The", "10"), movie(8, "Amélie", "10", { year: "2001" }), movie(9, "Don't Look Up", "10", { year: "2021" }), movie(10, "Look Up", "10"),
  movie(11, "Fast & Furious 9 (2021)", "10", { year: "2021" }), movie(12, "Fast and Furious", "10", { year: "2001" }), movie(13, "Furious 7", "10", { year: "2015" }),
  movie(14, "1917", "10", { year: "2019" }), movie(15, "2012", "10", { year: "2009" }), movie(16, "2012 Supernova", "10"), movie(17, "Tom & Jerry", "10", { year: "2021" }),
  movie(18, "X", "10"), movie(19, "A", "10", { year: "1999" }), movie(20, "I", "10"), movie(21, "日本語", "10"), movie(22, "Dragon", "10", { year: "2018" }), movie(23, "Dragon", "11"),
  movie(24, "Dragon Dragon", "10"), movie(25, "Rock'n'Roll", "10"), movie(26, "Darkknight", "10"), movie(27, "Midnight Express", "10", { year: "1978" }), movie(28, "Galaxy Quest", "10", { year: "1999" }),
  movie(29, "Shadow of the Dragon", "10", { year: "2018" }), movie(30, "The Captain", "10", { year: "2018" }),
];
LISTS.vod_streams_10 = hand10;
let id = 100;
for (let i = 0; i < 140; i++) LISTS.vod_streams_10.push(movie(id++, title(), "10", yearOf()));
LISTS.vod_streams_11 = [movie(23, "Dragon", "11"), movie(1, "Spider-Man again", "11", { year: "2002" }), movie(500, "Midnight Express", "11", { year: "1978" })];
for (let i = 0; i < 130; i++) LISTS.vod_streams_11.push(movie(id++, title(), "11", yearOf()));
// Category 12 is hidden: words only found here must not match.
LISTS.vod_streams_12 = [movie(900, "Zephyrwood Chronicles", "12", { year: "2020" }), movie(901, "Quillbert Returns", "12"), movie(902, "Dragon Zephyrwood", "12")];
for (let i = 0; i < 130; i++) LISTS.vod_streams_12.push(movie(id++, title(), "12", yearOf()));
LISTS.series_list_20 = [show(101, "Breaking Bridge"), show(102, "The Silent River", { year: "2015" }), show(103, "Dragon Chronicles", { year: "2011" }), show(104, "Galaxy Hunters"), show(105, "Winter Kingdom", { year: "2015" }),
  show(106, "Night & Day"), show(107, "The The"), show(108, "Dragon", { year: "2011" })];
for (let i = 0; i < 30; i++) LISTS.series_list_20.push(show(200 + i, title(), yearOf()));

const GENRES = [["1_movie_10", "movie"], ["1_movie_11", "movie"], ["1_movie_12", "movie"], ["1_movie_*", "movie"], ["1_series_20", "series"]];

const norm = (s: string) => s.normalize("NFKD").replace(/[̀-ͯ]/g, "").toLowerCase().replace(/&/g, " and ").replace(/['’`]/g, "").replace(/[^a-z0-9]+/g, " ").trim();
const typo = (w: string, kind: number) => {
  const i = Math.floor(w.length / 2);
  if (kind === 0) return w.slice(0, i) + w.slice(i + 1); // deleted
  if (kind === 1) return w.slice(0, i - 1) + w[i] + w[i - 1] + w.slice(i + 1); // swapped
  if (kind === 2) return w.slice(0, i) + (w[i] === "q" ? "z" : "q") + w.slice(i + 1); // substituted
  return w.slice(0, i) + "q" + w.slice(i); // inserted
};

function queries(type: "movie" | "series", more: any[] = []): { query: string; node?: boolean }[] {
  const out: { query: string; node?: boolean }[] = [];
  // Left to Node: nothing to match on.
  const add = (query: string, _was = false) => { const node = !normalizeText(query); out.push(node ? { query, node } : { query }); };
  const list = (LISTS[type === "movie" ? "vod_streams_10" : "series_list_20"] as any[]).concat(type === "movie" ? (LISTS.vod_streams_11 as any[]) : [], more);
  // From sampled titles: whole title, first word, 3-letter prefix, joined first two words, a typo each way.
  const pickRand = rng(7);
  for (let n = 0; n < (type === "movie" ? 24 : 8); n++) {
    const t = norm(list[Math.floor(pickRand() * list.length)].name);
    const ws = t.split(" ").filter((w) => w);
    if (ws.length === 0) continue;
    const longest = ws.reduce((a, b) => (b.length > a.length ? b : a));
    add(t);
    add(ws[0]);
    add(ws[0].slice(0, 3));
    if (ws.length > 1) add(ws[0] + ws[1]);
    if (longest.length >= 5) add(typo(longest, n % 4));
  }
  for (const q of ["a", "s", "d", "m", "w", "sh", "dr", "mi", "th", "wi", "fi", "st", "x", "1", "20"]) add(q);
  for (const q of ["spi", "spider", "spiderman", "spider man", "spider-man", "spider-ma", "spider man 2002", "2002", "bat", "batman", "dark knight", "the dark knight", "darkknight", "dark", "batman the dark knight", "batman: the dark knight",
    "the the", "the the the", "the", "an", "of and", "the of", "and", "a the", "amelie", "dont look up", "don't look up", "look up", "up look", "fast furious", "fast & furious", "fast and furious 9", "furious 9", "furious 2021", "fast furious 2021",
    "2021", "1917", "2012", "2019", "2012 supernova", "dragon 2018", "dragon 2011", "dragon", "dragon dragon", "dragon dragon dragon", "shadow of the dragon", "shadow dragon", "the captain 2018", "captain 2018", "tom & jerry", "tom and jerry", "tom jerry", "tom&jerry", "rock n roll", "rocknroll", "rock'n'roll",
    "qqqzzz", "xylophone zzz", "dragon qqqzzz", "midnight express", "midnight express 1978", "galaxy quest 1999", "1999", "night & day", "night and day", "winter kingdom", "winter kingdom 2015", "kingdom winter", "!!spider!!", "  batman  ", "batman,dark"]) add(q);
  // One-edit typos of the four kinds, on words of the catalog (and one only the hidden category has, with and without a typo).
  for (const w of ["midnight", "galaxy", "captain", "dragon", "shadow", "spiderman", "batman", "furious", "express", "kingdom"]) for (let k = 0; k < 4; k++) add(typo(w, k));
  for (const q of ["zephyrwood", "zephyrwod", "zephyrwood chronicles", "quillbert", "qulibert", "quillbert returns", "dragon zephyrwood", "dragon zephyrwod"]) add(q);
  for (const q of ["amélie", "AMÉLIE", "don’t look up", "日本語", "日本", "café", "spider–man", "ñ"]) add(q, true);
  for (const q of ["", "   ", "!!!", "&&", "' '"]) add(q, ["", "   ", "!!!", "' '"].includes(q));
  return out;
}

// Lists as the cache holds them after the provider updated them (written after the snapshot).
const changedMovies = (): Record<string, unknown[]> => {
  const r = rng(99);
  const pickW = <T,>(a: T[]) => a[Math.floor(r() * a.length)];
  const t = () => Array.from({ length: 2 + Math.floor(r() * 3) }, () => pickW(WORDS)).map((w, i) => (i === 0 || r() < 0.5 ? w[0].toUpperCase() + w.slice(1) : w)).join(" ");
  let n = 3000;
  const kept = (LISTS.vod_streams_11 as any[]).slice(0, 40);
  const list11: any[] = [
    ...kept,
    movie(n++, "Spider-Man: No Way Home", "11", { year: "2021" }), movie(n++, "Batman Returns", "11", { year: "1992-06-19" }), movie(n++, "Dragon Rising", "11", { year: 2018 }),
    movie(n++, "The Dragon's Lair", "11"), movie(n++, "Fast & Furious 10", "11", { year: "2023" }), movie(n++, "Midnight Express", "11", { year: "1978" }),
    movie(n++, 2012 as any, "11"), movie(n++, null as any, "11"), { num: n, stream_type: "movie", stream_id: n++, category_id: "11" }, movie(n++, "Zephyrwood Falls", "11", { year: "2020" }),
    movie(n++, "Dragon", "11", { year: "2011" }), movie(n++, "dragon", "11"), movie(n++, "DRAGON!", "11"), movie(n++, "The The", "11"), movie(n++, "A", "11", { year: true as any }),
    movie(n++, "Night & Day", "11", { year: "1999" }), movie(n++, "Nightfall", "11"), movie(n++, "Day Night", "11", { year: "99" }),
  ];
  for (let i = 0; i < 60; i++) list11.push(movie(n++, t(), "11", yearOf()));
  const list10 = (LISTS.vod_streams_10 as any[]).slice(0, 50).map((m: any, i: number) => (i % 9 === 0 ? { ...m, name: `${m.name} Extended` } : m));
  list10.push(movie(n++, "Spider-Man 2", "10", { year: "2004" }), movie(n++, "Spider Man Far From Home", "10", { year: "2019" }), movie(n++, "Dark Knight Returns", "10"));
  const list13: any[] = [movie(7001, "Quillbert Reborn", "13", { year: "2022" }), movie(7002, "Dragon Garden", "13"), movie(7003, "Thunder Road", "13", { year: "2012" }), movie(7004, "Spider Mania", "13")];
  for (let i = 0; i < 20; i++) list13.push(movie(7100 + i, t(), "13", yearOf()));
  return { vod_streams_10: list10, vod_streams_11: list11, vod_streams_13: list13 };
};
const changedSeries = (): Record<string, unknown[]> => ({
  series_list_20: [...(LISTS.series_list_20 as any[]).slice(0, 12), show(300, "Dragon Chronicles Reborn", { year: "2021" }), show(301, "Silent River 2", { year: "2015" }), show(302, "The Winter Kingdom"), show(303, "Galaxy"), show(304, "Hunters of the Galaxy")],
});
const changedNonAscii = (): Record<string, unknown[]> => ({
  vod_streams_11: [...(LISTS.vod_streams_11 as any[]).slice(0, 20), movie(3100, "Amélie 2", "11"), movie(3101, "Dragon Café", "11")],
});

async function main() {
  const { initDB, sequelize } = await import("../../../src/db");
  await initDB();
  const { loadSettings, saveSetting } = await import("../../../src/config/settings");
  await loadSettings();
  await saveSetting("catalogSnapshot", true);
  const run = (sql: string, replacements: unknown[] = []) => sequelize.query(sql, { replacements });
  const { ConfigProfile } = await import("../../../src/models/ConfigProfile");
  const { Genre } = await import("../../../src/models/Genre");
  const { GenreOverride } = await import("../../../src/models/GenreOverride");
  const { xtreamCache } = await import("../../../src/services/xtreamCache");

  await ConfigProfile.destroy({ where: {} });
  for (const pid of [1, 2]) await run("INSERT INTO config_profiles (id, name, isActive, config, createdAt, updatedAt) VALUES (?, ?, ?, '{}', ?, ?)", [pid, `P${pid}`, pid === 1 ? 1 : 0, AT, AT]);
  await ConfigProfile.update({ name: "touch" }, { where: { id: 99 } }); // clears the active-profile memo
  for (const [gid, type] of GENRES) {
    await run("INSERT INTO genres (id, title, number, alias, censored, type, profileId, createdAt, updatedAt) VALUES (?, ?, 1, ?, 0, ?, ?, ?, ?)", [gid, `T ${gid}`, gid, type, 1, AT, AT]);
  }
  await Genre.update({ title: "touch" }, { where: { id: "none" } }); // clears the genres memo
  const { setChangeCapture } = await import("../../../src/content/catalog/changes");
  await setChangeCapture(sequelize, true);
  for (const [key, list] of Object.entries(LISTS)) await xtreamCache.set(key, list);
  const { startCatalogSnapshot, catalogSnapshot } = await import("../../../src/content/catalog/store");
  await startCatalogSnapshot();
  const snap = catalogSnapshot();
  if (!snap) throw new Error("no snapshot");
  const dir = path.join(here, "catalog");
  for (const f of fs.readdirSync(dir)) if (/^search-\d+\.bin$/.test(f)) fs.rmSync(path.join(dir, f));
  const { dataDir } = await import("../../../src/infra/paths");
  const built = fs.readdirSync(path.join(dataDir, "catalog")).filter((f) => f.endsWith(".bin"));
  if (built.length !== 1) throw new Error(`snapshot files: ${built}`);
  const file = `search-${snap.version}.bin`;
  fs.copyFileSync(path.join(dataDir, "catalog", built[0]), path.join(dir, file));

  // One whole category hidden for the active profile.
  await GenreOverride.destroy({ where: {} });
  await GenreOverride.create({ genre_key: "p1:movie_12", hidden: true } as any);

  const { allView } = await import("../../../src/content/catalog/views");
  const views = [];
  let total = 0;
  for (const type of ["movie", "series"] as const) {
    const view: any = await allView(type, 1);
    if (!view) throw new Error(`no ${type} view`);
    const raw = Array.from(view.refs as Int32Array);
    if (raw.some((r) => r < 0)) throw new Error("extra entries in the view");
    const cases = queries(type).map(({ query, node }) => {
      const positions = Array.from(view.searchPositions(query) as ArrayLike<number>);
      return node ? { query, node, positions } : { query, positions };
    });
    total += cases.length;
    views.push({ type, raw, cases });
    console.log(`${type}: ${raw.length} positions, ${cases.length} queries, ${cases.filter((c) => c.positions.length > 0).length} with hits`);
  }
  // Views with lists written after the snapshot was built.
  const writeLists = async (lists: Record<string, unknown[]>) => { for (const [key, list] of Object.entries(lists)) await xtreamCache.set(key, list); };
  const putBack = async (lists: Record<string, unknown[]>) => {
    for (const key of Object.keys(lists)) { if (LISTS[key]) await xtreamCache.set(key, LISTS[key]); else await xtreamCache.delete(key); }
  };
  // A category the snapshot has no list for: visible, its list written after.
  await run("INSERT INTO genres (id, title, number, alias, censored, type, profileId, createdAt, updatedAt) VALUES ('1_movie_13', 'T 1_movie_13', 1, '1_movie_13', 0, 'movie', 1, ?, ?)", [AT, AT]);
  await Genre.update({ title: "touch" }, { where: { id: "none" } });
  const scenarios: { name: string; type: "movie" | "series"; lists: Record<string, unknown[]>; order: string[]; nonAscii?: boolean }[] = [
    { name: "movie lists changed", type: "movie", lists: changedMovies(), order: ["vod_streams_10", "vod_streams_11", "vod_streams_13"] },
    { name: "one movie list changed", type: "movie", lists: { vod_streams_11: changedMovies().vod_streams_11 }, order: ["vod_streams_11"] },
    { name: "a list the snapshot lacks", type: "movie", lists: { vod_streams_13: changedMovies().vod_streams_13 }, order: ["vod_streams_13"] },
    { name: "series list changed", type: "series", lists: changedSeries(), order: ["series_list_20"] },
    { name: "a changed title that is not ASCII", type: "movie", lists: changedNonAscii(), order: ["vod_streams_11"] },
  ];
  for (const sc of scenarios) {
    await writeLists(sc.lists);
    const view: any = await allView(sc.type, 1);
    if (!view) throw new Error(`${sc.name}: no view`);
    const raw = Array.from(view.refs as Int32Array);
    if (!raw.some((r) => r < 0)) throw new Error(`${sc.name}: no extra entries`);
    const more = sc.order.flatMap((k) => sc.lists[k] as any[]).filter((i: any) => typeof i?.name === "string");
    const cases = queries(sc.type, more).map(({ query, node }) => {
      const positions = Array.from(view.searchPositions(query) as ArrayLike<number>);
      return node ? { query, node, positions } : { query, positions };
    });
    // Titles of the changed lists, whole and in part, ranked with the snapshot's.
    const extra = more.slice(0, 120);
    for (const m of extra) {
      const q = norm(String(m.name));
      if (!q) continue;
      for (const query of [q, q.split(" ")[0], q.slice(0, 4)]) cases.push({ query, positions: Array.from(view.searchPositions(query) as ArrayLike<number>) });
    }
    total += cases.length;
    views.push({ type: sc.type, name: sc.name, raw, changed: sc.order.map((k) => JSON.stringify(sc.lists[k])), nonAscii: !!sc.nonAscii, cases });
    console.log(`${sc.name}: ${raw.length} positions (${raw.filter((r) => r < 0).length} extra), ${cases.length} queries, ${cases.filter((c) => c.positions.length > 0).length} with hits`);
    await putBack(sc.lists);
  }
  fs.writeFileSync(path.join(here, "catalog-search.json"), JSON.stringify({ file, views }) + "\n");
  console.log(`${file}: ${fs.statSync(path.join(dir, file)).size} bytes, ${total} cases`);
  await sequelize.close();
}

main().then(() => process.exit(0), (e) => { console.error(e); process.exit(1); });
