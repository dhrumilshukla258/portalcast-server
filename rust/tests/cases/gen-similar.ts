// Writes rust/tests/cases/similar.json: "More like this" from Node's own function
// (src/content/home.ts similarTitles) on a temp database read without the catalog snapshot.
// Also records Discover's index as Node built it (ids, types, languages, genre postings in
// their order), which rust/crates/discover/src/similar.rs's tests rebuild in memory.
// Run: node scripts/in-temp.mjs rust/tests/cases/gen-similar.ts
import fs from "fs";
import os from "os";
import path from "path";

const SECRET = "test-secret-for-the-route-parity-cases-only-9876543210";
process.env.JWT_SECRET = SECRET;
process.env.SQLITE_DB_PATH = fs.mkdtempSync(path.join(os.tmpdir(), "pc-gen-similar-"));
const here = path.dirname(new URL(import.meta.url).pathname.replace(/^\/([A-Za-z]:)/, "$1"));

const AT = "2026-12-22 10:00:00.000 +00:00";
const TABLES = ["content_meta", "content_genres", "people", "title_people", "content_overrides"];

async function main() {
  const { initDB, sequelize } = await import("../../../src/db");
  await initDB();
  const { loadSettings, saveSetting } = await import("../../../src/config/settings");
  await loadSettings();
  await saveSetting("catalogSnapshot", false);
  const { similarTitles } = await import("../../../src/content/home");
  const { getDiscoverIndex } = await import("../../../src/content/discoverIndex");

  const run = (sql: string, replacements: unknown[] = []) => sequelize.query(sql, { replacements });
  const rows = async (sql: string) => (await sequelize.query(sql))[0] as Record<string, unknown>[];
  const meta = (m: Record<string, unknown>) => {
    const cols = Object.keys(m);
    return run(`INSERT INTO content_meta (${cols.map((c) => `\`${c}\``).join(", ")}, createdAt, updatedAt) VALUES (${cols.map(() => "?").join(", ")}, ?, ?)`, [...Object.values(m), AT, AT]);
  };
  let seed = 4242;
  const rnd = () => {
    seed = (seed + 0x6d2b79f5) | 0;
    let t = Math.imul(seed ^ (seed >>> 15), 1 | seed);
    t = (t + Math.imul(t ^ (t >>> 7), 61 | t)) ^ t;
    return ((t ^ (t >>> 14)) >>> 0) / 4294967296;
  };
  const pick = <T,>(xs: T[]) => xs[Math.floor(rnd() * xs.length)];
  const GENRES = ["Action", "Drama", "Comedy", "Thriller", "Sci-Fi", "Romance"];
  const LANGS = ["en", "hi", "ta", null, "en", "hi"];

  // People: 10, all with a TMDB id.
  for (let p = 1; p <= 10; p++) await run("INSERT INTO people (id, tmdbPersonId, name) VALUES (?, ?, ?)", [p, 100 + p, `Person ${p}`]);

  // 36 titles (movies, a few series). Every 4th has a second copy in its group, every 9th a
  // copy that is not enriched anywhere (no representative at all in the index).
  const N = 36;
  const titles: { id: string; type: string; tmdb: number | null }[] = [];
  for (let i = 1; i <= N; i++) {
    const type = i % 7 === 0 ? "series" : "movie";
    const id = `${type}_${i}`;
    const tmdb = i % 11 === 0 ? null : 1000 + i;
    const group = `${type}:g${i}`;
    titles.push({ id, type, tmdb });
    await meta({ id, type, tmdbId: tmdb, groupKey: group, isRepresentative: 1, originalLanguage: LANGS[i % LANGS.length], enrichedAt: `2026-12-${String(1 + (i % 20)).padStart(2, "0")} 10:00:00.000 +00:00`, name: `Title ${i}` });
    const genres = new Set<string>();
    const n = 1 + Math.floor(rnd() * 3);
    while (genres.size < n) genres.add(pick(GENRES));
    for (const g of genres) await run("INSERT INTO content_genres (contentId, value, isRepresentative) VALUES (?, ?, 1)", [id, g]);
    // a duplicate tag row: the index dedupes it
    if (i % 10 === 0) await run("INSERT INTO content_genres (contentId, value, isRepresentative) VALUES (?, ?, 1)", [id, [...genres][0]]);
    if (i % 4 === 0) {
      await meta({ id: `${id}_hd`, type, tmdbId: tmdb, groupKey: group, isRepresentative: 0, originalLanguage: LANGS[i % LANGS.length], name: `Title ${i} HD` });
      await run("INSERT INTO content_genres (contentId, value, isRepresentative) VALUES (?, ?, 0)", [`${id}_hd`, "Action"]);
    }
    if (i % 9 === 0) await meta({ id: `${type}_x${i}`, type, tmdbId: 5000 + i, groupKey: `${type}:gx${i}`, isRepresentative: 0, originalLanguage: "en", name: `Unlisted ${i}` });
    // People: a director or creator, 2-7 cast in billing order, sometimes a writer.
    const key = tmdb ? `${type}:${tmdb}` : id;
    const crew = 1 + Math.floor(rnd() * 10);
    await run("INSERT INTO title_people (titleKey, personId, kind, role, sortOrder) VALUES (?, ?, ?, ?, ?)", [key, crew, type === "series" ? "creator" : "director", null, 0]);
    const cast = new Set<number>();
    const c = 2 + Math.floor(rnd() * 6);
    while (cast.size < c) cast.add(1 + Math.floor(rnd() * 10));
    let order = 0;
    for (const p of cast) await run("INSERT INTO title_people (titleKey, personId, kind, role, sortOrder) VALUES (?, ?, 'cast', ?, ?)", [key, p, `Role ${p}`, order++]);
    if (i % 5 === 0) await run("INSERT INTO title_people (titleKey, personId, kind, role, sortOrder) VALUES (?, ?, 'writer', ?, ?)", [key, 1 + Math.floor(rnd() * 10), "Story", 0]);
  }
  // One copy's own list (a local title keyed by content id): the crew listed only there.
  await meta({ id: "movie_local1", type: "movie", groupKey: "movie:local1", isRepresentative: 1, originalLanguage: "en", enrichedAt: AT, name: "Local" });
  await run("INSERT INTO content_genres (contentId, value, isRepresentative) VALUES ('movie_local1', 'Action', 1), ('movie_local1', 'Drama', 1)");
  await run("INSERT INTO title_people (titleKey, personId, kind, role, sortOrder) VALUES ('movie_local1', 1, 'director', NULL, 0), ('movie_local1', 2, 'cast', 'A', 0), ('movie_local1', 1, 'cast', 'B', 1)");
  // Hidden titles (and rows that are not).
  for (const id of ["movie_3", "movie_10", "series_14"]) await run("INSERT INTO content_overrides (item_key, item_type, hidden, createdAt, updatedAt) VALUES (?, ?, 1, ?, ?)", [id, id.split("_")[0], AT, AT]);
  await run("INSERT INTO content_overrides (item_key, item_type, hidden, createdAt, updatedAt) VALUES ('movie_5', 'movie', 0, ?, ?)", [AT, AT]);
  await run("INSERT INTO content_overrides (item_key, item_type, hidden, createdAt, updatedAt) VALUES ('movie_6', 'live', 1, ?, ?)", [AT, AT]);

  const tables: Record<string, unknown> = {};
  // Columns that are NULL are left out of the dump (they load as NULL again), to keep it small.
  for (const t of TABLES) tables[t] = (await rows(`SELECT * FROM \`${t}\` ORDER BY rowid`)).map((r) => Object.fromEntries(Object.entries(r).filter(([, v]) => v !== null)));

  const idx = await getDiscoverIndex();
  const index = {
    ids: idx.ids,
    type: [...idx.type],
    lang: [...idx.lang].map((l) => (l >= 0 ? idx.langs[l] : null)),
    genres: [...idx.postings.genre].map(([g, list]) => [g, [...list]]),
  };

  const asks: [string, number][] = [];
  for (const t of titles) asks.push([t.id, 20]);
  asks.push(["movie_1", 3], ["movie_2", 5], ["movie_8", 30], ["series_7", 20], ["movie_4_hd", 20], ["movie_8_hd", 10], ["movie_local1", 20]);
  asks.push(["movie_x9", 20], ["series_x18", 20], ["movie_nowhere", 20], ["movie_1", 0]);
  const cases = [];
  for (const [id, limit] of asks) cases.push({ id, limit, ids: await similarTitles(id, limit) });
  const nonempty = cases.filter((c) => c.ids.length).length;
  if (cases.length < 25 || nonempty < 20) throw new Error(`${cases.length} cases, ${nonempty} with titles`);
  const file = path.join(here, "similar.json");
  fs.writeFileSync(file, JSON.stringify({ secret: SECRET, tables, index, cases }) + "\n");
  console.log(`similar.json: ${cases.length} cases (${nonempty} with titles), ${fs.statSync(file).size} bytes`);
}

main().then(() => process.exit(0), (e) => { console.error(e); process.exit(1); });
