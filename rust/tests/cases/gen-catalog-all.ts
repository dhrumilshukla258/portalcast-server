// Writes rust/tests/cases/catalog-all.json and the snapshot file it reads
// (rust/tests/cases/catalog/all-<version>.bin): what Node's "All Movies" / "All Series" list gives
// (src/content/catalog/all.ts allPage without a search, over views.ts): the visible categories'
// lists in genre order, with the content manager's overrides (renamed, hidden, moved out, moved
// in, ordered), for the active profile, and lists written after the snapshot was built (the same
// list written again; lists that really changed, a visible category the snapshot has no list for,
// items moved in from a changed list, overrides over a changed list's items). Each case: the
// tables Rust reads, then the list's length and pages as JSON text. rust/crates/catalog/src/catalog_all.rs must
// give the same (`rustNone`: Node answers but Rust leaves it to Node; a null length: Node has no
// list).
// Run: node scripts/in-temp.mjs rust/tests/cases/gen-catalog-all.ts
import fs from "fs";
import os from "os";
import path from "path";

process.env.SQLITE_DB_PATH = fs.mkdtempSync(path.join(os.tmpdir(), "pc-gen-catalog-all-"));
const here = path.dirname(new URL(import.meta.url).pathname.replace(/^\/([A-Za-z]:)/, "$1"));

const AT = "2026-12-15 10:00:00.000 +00:00";
const movie = (id: number, name: string, extra: Record<string, unknown> = {}) => ({ num: id, name, stream_type: "movie", stream_id: id, stream_icon: `http://portal.invalid/${id}.jpg`, rating: "7.1", added: "1700000000", category_id: "10", ...extra });
const LISTS: Record<string, unknown[]> = {
  vod_streams_10: [movie(1, "Alpha"), movie(2, "Beta", { rating_5based: 3.55, year: "2001" }), movie(3, "Gamma"), movie(4, "Delta \"quoted\" 日本")],
  vod_streams_11: [movie(5, "Epsilon"), movie(6, "Zeta"), movie(1, "Alpha again")],
  vod_streams_12: [movie(7, "Eta"), movie(8, "Theta", { container_extension: "mkv" })],
  vod_streams_13: [movie(9, "Iota (not listed)")],
  series_list_20: [{ num: 1, name: "Show One", series_id: 101, cover: "http://portal.invalid/s.jpg" }, { num: 2, name: "Show Two", series_id: 102 }],
};
const GENRES = [
  ["1_movie_10", "movie"], ["1_movie_11", "movie"], ["1_movie_12", "movie"], ["1_movie_*", "movie"],
  ["1_series_20", "series"], ["2_movie_13", "movie"], ["1_movie_14", "movie"], ["1_movie_15", "movie"],
];
type Ov = { key: string; type?: string; display_name?: string | null; hidden?: number; target?: string | null; original?: string | null; sort_order?: number | null };
type GOv = { key: string; hidden?: number };
type Scenario = { name: string; active?: number | null; overrides?: Ov[]; genreOverrides?: GOv[]; rewrite?: Record<string, unknown[]>; type?: "movie" | "series"; rustNone?: boolean };
const scenarios: Scenario[] = [
  { name: "plain" },
  { name: "series", type: "series" },
  { name: "hidden category", genreOverrides: [{ key: "p1:movie_11", hidden: 1 }] },
  { name: "hidden category, old key", genreOverrides: [{ key: "movie_12", hidden: 1 }] },
  { name: "renamed, hidden, moved out", overrides: [{ key: "movie_1", display_name: "Alpha (renamed)" }, { key: "movie_2", hidden: 1 }, { key: "movie_3", target: "12", original: "10" }, { key: "movie_4", display_name: "" }] },
  { name: "moved in", overrides: [{ key: "movie_9", target: "*", original: "13", display_name: "Iota in" }, { key: "movie_8", target: "*", original: "12" }, { key: "movie_77", target: "*", original: "13" }] },
  { name: "ordered", overrides: [{ key: "movie_6", sort_order: 0 }, { key: "movie_1", sort_order: 5 }, { key: "movie_3", sort_order: 5, display_name: "Gamma 5" }, { key: "movie_7", sort_order: -2, hidden: 1 }] },
  { name: "other type's overrides", overrides: [{ key: "series_101", type: "series", display_name: "S" }, { key: "movie_5", type: "series", hidden: 1 }] },
  { name: "no active profile", active: null },
  { name: "other profile", active: 2 },
  { name: "list written again, same", rewrite: { vod_streams_11: LISTS.vod_streams_11 } },
  { name: "list changed", rewrite: { vod_streams_11: [movie(5, "Epsilon"), movie(60, "New")] } },
  { name: "list changed, emptied", rewrite: { vod_streams_11: [] } },
  { name: "list changed, deleted", rewrite: { vod_streams_11: null as any } },
  { name: "several lists changed", rewrite: { vod_streams_10: [movie(1, "Alpha"), movie(2, "Beta new", { year: "2001" }), movie(70, "Seventy")], vod_streams_12: [movie(7, "Eta"), movie(80, "Eighty"), movie(81, "Eighty one")] } },
  { name: "a visible category without a list", rewrite: {} },
  { name: "a list the snapshot lacks", rewrite: { vod_streams_14: [movie(90, "Ninety"), movie(91, "Ninety one"), movie(5, "Epsilon again")] } },
  { name: "lists the snapshot lacks, one empty", rewrite: { vod_streams_14: [], vod_streams_15: [movie(95, "Ninety five")] } },
  { name: "changed list, series", type: "series", rewrite: { series_list_20: [{ num: 1, name: "Show One", series_id: 101 }, { num: 3, name: "Show Three", series_id: 103, cover: "http://portal.invalid/3.jpg" }] } },
  { name: "changed list, renamed hidden and ordered", rewrite: { vod_streams_11: [movie(5, "Epsilon"), movie(60, "New"), movie(61, "Newer"), movie(62, "Newest")] }, overrides: [{ key: "movie_60", display_name: "New (renamed)" }, { key: "movie_61", hidden: 1 }, { key: "movie_62", sort_order: 0 }, { key: "movie_3", sort_order: 1 }] },
  { name: "changed list, moved out", rewrite: { vod_streams_11: [movie(5, "Epsilon"), movie(60, "New")] }, overrides: [{ key: "movie_60", target: "12", original: "11" }] },
  { name: "moved in from a changed list", rewrite: { vod_streams_13: [movie(9, "Iota (not listed)"), movie(97, "Moved from changed", { rating_5based: 4 })] }, overrides: [{ key: "movie_97", target: "*", original: "13", display_name: "Changed moved in" }, { key: "movie_9", target: "*", original: "13" }] },
  { name: "moved in from a list the snapshot lacks", rewrite: { vod_streams_77: [movie(98, "From a new list")] }, overrides: [{ key: "movie_98", target: "*", original: "77" }, { key: "movie_99", target: "*", original: "78" }] },
  { name: "moved in, ordered", overrides: [{ key: "movie_9", target: "*", original: "13", sort_order: 0 }, { key: "movie_8", target: "*", original: "12", sort_order: 1 }] },
  { name: "changed list with a fractional number", rewrite: { vod_streams_11: [{ ...movie(5, "Epsilon"), rating: 7.25 }] } },
  { name: "changed list, an id Rust cannot read", rewrite: { vod_streams_11: [{ ...movie(5, "Epsilon"), stream_id: [5] }] }, rustNone: true },
];
const PAGES: [number, number][] = [[0, 14], [0, 3], [3, 3], [8, 14], [100, 14]];

async function main() {
  const { initDB, sequelize } = await import("../../../src/db");
  await initDB();
  const { loadSettings, saveSetting } = await import("../../../src/config/settings");
  await loadSettings();
  await saveSetting("catalogSnapshot", true);
  const run = (sql: string, replacements: unknown[] = []) => sequelize.query(sql, { replacements });
  const rows = async (sql: string) => (await sequelize.query(sql))[0] as Record<string, unknown>[];
  const { ConfigProfile } = await import("../../../src/models/ConfigProfile");
  const { Genre } = await import("../../../src/models/Genre");
  const { GenreOverride } = await import("../../../src/models/GenreOverride");
  const { ContentOverride } = await import("../../../src/models/ContentOverride");
  const { xtreamCache } = await import("../../../src/services/xtreamCache");
  const setActive = async (active: number | null) => {
    await ConfigProfile.destroy({ where: {} });
    for (const id of [1, 2]) await run("INSERT INTO config_profiles (id, name, isActive, config, createdAt, updatedAt) VALUES (?, ?, ?, '{}', ?, ?)", [id, `P${id}`, active === id ? 1 : 0, AT, AT]);
    await ConfigProfile.update({ name: "touch" }, { where: { id: 99 } }); // clears the active-profile memo
  };

  // The catalog the snapshot is built from.
  await setActive(1);
  for (const [id, type] of GENRES) {
    const profileId = Number(id.split("_")[0]);
    await run("INSERT INTO genres (id, title, number, alias, censored, type, profileId, createdAt, updatedAt) VALUES (?, ?, 1, ?, 0, ?, ?, ?, ?)", [id, `T ${id}`, id, type, profileId, AT, AT]);
  }
  await Genre.update({ title: "touch" }, { where: { id: "none" } }); // clears the genres memo
  // The change log is on before the lists are written, as on a running server.
  const { setChangeCapture } = await import("../../../src/content/catalog/changes");
  await setChangeCapture(sequelize, true);
  for (const [key, list] of Object.entries(LISTS)) await xtreamCache.set(key, list);
  const { startCatalogSnapshot, catalogSnapshot } = await import("../../../src/content/catalog/store");
  await startCatalogSnapshot();
  const snap = catalogSnapshot();
  if (!snap) throw new Error("no snapshot");
  const dir = path.join(here, "catalog");
  for (const f of fs.readdirSync(dir)) if (/^all-\d+\.bin$/.test(f)) fs.rmSync(path.join(dir, f));
  const { dataDir } = await import("../../../src/infra/paths");
  const built = fs.readdirSync(path.join(dataDir, "catalog")).filter((f) => f.endsWith(".bin"));
  if (built.length !== 1) throw new Error(`snapshot files: ${built}`);
  const file = `all-${snap.version}.bin`;
  fs.copyFileSync(path.join(dataDir, "catalog", built[0]), path.join(dir, file));

  const { allPage } = await import("../../../src/content/catalog/all");
  const cases = [];
  for (const s of scenarios) {
    await setActive(s.active === undefined ? 1 : s.active);
    await GenreOverride.destroy({ where: {} });
    await ContentOverride.destroy({ where: {} });
    for (const o of s.genreOverrides ?? []) await GenreOverride.create({ genre_key: o.key, hidden: !!o.hidden } as any);
    for (const o of s.overrides ?? []) {
      await ContentOverride.create({
        item_key: o.key, item_type: o.type ?? o.key.split("_")[0], display_name: o.display_name ?? null, hidden: !!o.hidden,
        target_category_id: o.target ?? null, original_category_id: o.original ?? null, sort_order: o.sort_order ?? null,
      } as any);
    }
    // Lists written after the build, then put back (each case starts from the built catalog).
    for (const [key, list] of Object.entries(s.rewrite ?? {})) { if (list === null) await xtreamCache.delete(key); else await xtreamCache.set(key, list); }
    const { getActiveProfileId } = await import("../../../src/routes/stalkerV2/shared");
    const profileId = (await getActiveProfileId()) || 0;
    const type = s.type ?? "movie";
    const list = await allPage(type, profileId);
    const tables = {
      genres: await rows("SELECT id, title, number, alias, censored, type, profileId FROM genres ORDER BY rowid"),
      genre_overrides: await rows("SELECT genre_key, display_name, hidden, sort_order, virtual, virtual_title, holds FROM genre_overrides ORDER BY rowid"),
      content_overrides: await rows("SELECT item_key, item_type, display_name, hidden, target_category_id, original_category_id, sort_order FROM content_overrides ORDER BY rowid"),
      catalog_changes: await rows("SELECT seq, tbl, key FROM catalog_changes WHERE tbl = 'list' ORDER BY seq"),
      xtream_cache: await rows("SELECT key, value FROM xtream_cache WHERE key GLOB 'vod_streams_*' OR key GLOB 'series_list_*' ORDER BY key"),
    };
    cases.push({
      name: s.name,
      active: s.active === undefined ? 1 : s.active,
      type,
      tables,
      rustNone: !!s.rustNone,
      length: list ? list.length : null,
      pages: list && !s.rustNone ? PAGES.map(([offset, count]) => ({ offset, count, items: list.page(offset, count).map((i: unknown) => JSON.stringify(i)) })) : [],
    });
    for (const key of Object.keys(s.rewrite ?? {})) { if (LISTS[key]) await xtreamCache.set(key, LISTS[key]); else await xtreamCache.delete(key); }
  }
  fs.writeFileSync(path.join(here, "catalog-all.json"), JSON.stringify({ file, version: snap.version, at: AT, cases }, null, 1) + "\n");
  console.log(`${file}: ${fs.statSync(path.join(dir, file)).size} bytes, ${cases.length} cases`);
  await sequelize.close();
}

main().then(() => process.exit(0), (e) => { console.error(e); process.exit(1); });
