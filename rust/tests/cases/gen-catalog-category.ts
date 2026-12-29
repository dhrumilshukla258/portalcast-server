// Writes rust/tests/cases/catalog-category.json and the snapshot file it reads
// (rust/tests/cases/catalog/category-<version>.bin): the browse list of ONE category (no search)
// as the movies / series routes (src/routes/stalkerV2/movies.ts, series.ts) build it before
// enrichArtworkFromTmdb: getOrRefreshVodStreams / getOrRefreshSeriesList, the route's own field
// changes (repeated here: they are inline in the handlers), the real applyPortalItemOverrides
// with searching off, and the real putCategoryList / peekCategoryList. Each case: the tables Rust
// reads, then the list's length and pages as JSON text. A case Node would answer from the portal
// (a list missing, empty or past its expiry) is not run: Rust must leave it to Node (`nodeSkipped`).
// A list written after the snapshot was built is read from the cache as Node does (changed lists,
// a list the snapshot lacks, items moved in from them); `rustNone` is where Node answers but Rust
// leaves it to Node.
// Run: node scripts/in-temp.mjs rust/tests/cases/gen-catalog-category.ts
import fs from "fs";
import os from "os";
import path from "path";

process.env.SQLITE_DB_PATH = fs.mkdtempSync(path.join(os.tmpdir(), "pc-gen-catalog-category-"));
const here = path.dirname(new URL(import.meta.url).pathname.replace(/^\/([A-Za-z]:)/, "$1"));

const AT = "2026-12-15 10:00:00.000 +00:00";
// A movie as the cache holds it (xtreamCache.ts mapVodItem), and an older one without the
// portal-native fields.
const vod = (id: number, name: string, cat: string, extra: Record<string, unknown> = {}) => ({
  num: id, name, stream_type: "movie", stream_id: id, stream_icon: `http://portal.invalid/${id}.jpg`, rating: 7, year: "2001",
  added: "1700000000", category_id: cat, container_extension: "m3u8",
  screenshot_uri: `http://portal.invalid/${id}.jpg`, description: "", actors: "", genres_str: "Drama", rating_imdb: "7.1", duration: 90, ...extra,
});
const legacy = (id: number, name: string, cat: string) => ({ num: id, name, stream_type: "movie", stream_id: id, stream_icon: `http://portal.invalid/${id}.jpg`, rating: "7.1", added: "1700000000", category_id: cat });
const show = (id: number, name: string, cat: string, extra: Record<string, unknown> = {}) => ({
  num: id, name, series_id: id, cover: `http://portal.invalid/s${id}.jpg`, plot: `Plot ${id}`, cast: "A, B", director: "", genre: "Drama",
  releaseDate: "2001", last_modified: "1700000000", rating: 7, category_id: cat, youtube_trailer: "", episode_run_time: "", backdrop_path: [],
  screenshot_uri: `http://portal.invalid/s${id}.jpg`, description: `Plot ${id}`, actors: "A, B", genres_str: "Drama", rating_imdb: "7", ...extra,
});
const range = (from: number, to: number) => Array.from({ length: to - from + 1 }, (_, i) => from + i);
const LISTS: Record<string, unknown[]> = {
  vod_streams_10: range(1, 36).map((i) => vod(i, i === 7 ? "Seven \"quoted\" 日本" : `Movie ${i}`, "10")),
  vod_streams_11: [...range(101, 106).map((i) => vod(i, `Eleven ${i}`, "11", i === 102 ? { name: undefined } : {})), legacy(111, "Old eleven", "11")],
  vod_streams_12: range(201, 204).map((i) => vod(i, `Twelve ${i}`, "12")),
  vod_streams_13: range(301, 303).map((i) => vod(i, `Thirteen ${i}`, "13")),
  vod_streams_14: [],
  series_list_20: range(1, 20).map((i) => show(i, `Show ${i}`, "20")),
  series_list_21: range(51, 55).map((i) => show(i, `Other show ${i}`, "21")),
};
const GENRES = [["1_movie_10", "movie"], ["1_movie_11", "movie"], ["1_movie_12", "movie"], ["1_series_20", "series"]];
type Ov = { key: string; type?: string; display_name?: string | null; hidden?: number; target?: string | null; original?: string | null; sort_order?: number | null };
type Scenario = {
  name: string; type?: "movie" | "series"; category?: string; overrides?: Ov[]; rewrite?: Record<string, unknown[]>;
  expire?: string; rustNone?: boolean; nodeSkipped?: boolean; pages?: [number, number][];
};
const LONG: [number, number][] = [[0, 14], [28, 14], [42, 14], [5, 3]];
const SHORT: [number, number][] = [[0, 14], [14, 14], [28, 14]];
const TWO: [number, number][] = [[0, 14], [14, 14]];
const scenarios: Scenario[] = [
  { name: "plain", pages: LONG },
  { name: "series", type: "series", category: "20", pages: LONG },
  { name: "renamed, hidden, moved out", overrides: [{ key: "movie_1", display_name: "Movie 1 (renamed)" }, { key: "movie_2", hidden: 1 }, { key: "movie_3", target: "12", original: "10" }, { key: "movie_4", display_name: "" }, { key: "movie_7", display_name: "Seven again" }], pages: TWO },
  { name: "moved to this category's own id", overrides: [{ key: "movie_5", target: "10", original: null, display_name: "Five" }, { key: "movie_6", target: "" }], pages: TWO },
  { name: "moved in", overrides: [{ key: "movie_101", target: "10", original: "11", display_name: "Eleven in" }, { key: "movie_102", target: "10", original: "11" }, { key: "movie_103", target: "10", original: "11", display_name: "" }, { key: "movie_104", target: "10", original: "11", hidden: 1 }, { key: "movie_999", target: "10", original: "11" }, { key: "movie_201", target: "10", original: "12" }], pages: LONG },
  { name: "moved in what is already there", overrides: [{ key: "movie_5", target: "10", original: "11", display_name: "Five again" }, { key: "movie_105", target: "10", original: "11" }], pages: TWO },
  { name: "moved in, not the original category's own", overrides: [{ key: "movie_301", target: "10", original: "13", display_name: "Thirteen" }, { key: "movie_302", target: "12", original: "13" }], pages: SHORT },
  { name: "ordered", overrides: [{ key: "movie_6", sort_order: 0 }, { key: "movie_1", sort_order: 5 }, { key: "movie_3", sort_order: 5, display_name: "Three 5" }, { key: "movie_7", sort_order: -2, hidden: 1 }, { key: "movie_9", sort_order: null, display_name: "Nine" }, { key: "movie_201", target: "10", original: "12", sort_order: 2 }], pages: LONG },
  { name: "ordered, series", type: "series", category: "20", overrides: [{ key: "series_3", sort_order: 1 }, { key: "series_1", sort_order: 7, display_name: "One" }], pages: TWO },
  { name: "other type's overrides", overrides: [{ key: "series_1", type: "series", display_name: "S" }, { key: "series_5", type: "series", hidden: 1 }], pages: TWO },
  { name: "list written again, same", rewrite: { vod_streams_10: LISTS.vod_streams_10 }, overrides: [{ key: "movie_101", target: "10", original: "11" }], pages: TWO },
  { name: "list changed", rewrite: { vod_streams_10: [vod(1, "Movie 1", "10"), vod(60, "New", "10"), vod(61, "Newer \"quoted\"", "10", { year: "" })] }, pages: SHORT },
  { name: "list changed, many items", rewrite: { vod_streams_10: range(1, 60).map((i) => vod(i, `Changed ${i}`, "10")) }, overrides: [{ key: "movie_3", display_name: "Three" }, { key: "movie_4", hidden: 1 }, { key: "movie_5", sort_order: 0 }], pages: [[0, 14], [42, 14]] },
  { name: "changed list, series", type: "series", category: "20", rewrite: { series_list_20: [show(1, "Show One", "20"), show(30, "Show Thirty", "20", { cover: "", screenshot_uri: "" })] }, overrides: [{ key: "series_30", display_name: "Thirty" }], pages: SHORT },
  { name: "list changed, emptied", rewrite: { vod_streams_10: [] }, rustNone: true, nodeSkipped: true },
  { name: "source of a moved in item changed", overrides: [{ key: "movie_101", target: "10", original: "11" }, { key: "movie_150", target: "10", original: "11", display_name: "New in eleven" }], rewrite: { vod_streams_11: [vod(101, "Changed", "11"), vod(150, "A new one", "11")] }, pages: TWO },
  { name: "source of a moved in item changed, item gone", overrides: [{ key: "movie_101", target: "10", original: "11" }], rewrite: { vod_streams_11: [vod(150, "A new one", "11")] }, pages: TWO },
  { name: "another list changed, no item moved in from it", rewrite: { vod_streams_13: [vod(301, "Changed", "13")] }, overrides: [{ key: "movie_101", target: "10", original: "11" }], pages: TWO },
  { name: "moved in from a list the snapshot lacks", overrides: [{ key: "movie_401", target: "10", original: "77" }, { key: "movie_402", target: "10", original: "78" }], rewrite: { vod_streams_77: [vod(401, "Not in the snapshot", "77")] }, pages: TWO },
  { name: "category the snapshot lacks, the cache has it", category: "88", rewrite: { vod_streams_88: range(1, 5).map((i) => vod(880 + i, `Eighty-eight ${i}`, "88")) }, pages: TWO },
  { name: "changed list with a fractional number", rewrite: { vod_streams_10: [{ ...vod(1, "Movie 1", "10"), rating: 7.25 }] } },
  { name: "moved in item without the portal's fields", overrides: [{ key: "movie_111", target: "10", original: "11" }], rustNone: true },
  { name: "series moved in has no series flag", type: "series", category: "20", overrides: [{ key: "series_51", target: "20", original: "21" }], rustNone: true },
  { name: "list past its expiry", category: "12", expire: "vod_streams_12", rustNone: true, nodeSkipped: true },
  { name: "category with no list at all", category: "99", rustNone: true, nodeSkipped: true },
  { name: "empty list", category: "14", rustNone: true, nodeSkipped: true },
  { name: "a small category", category: "12", pages: [[0, 14], [2, 14]] },
];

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
  const { ContentOverride } = await import("../../../src/models/ContentOverride");
  const { xtreamCache, getOrRefreshVodStreams, getOrRefreshSeriesList, clearXtreamMem } = await import("../../../src/services/xtreamCache");
  const { applyPortalItemOverrides } = await import("../../../src/content/overrides");
  const { peekCategoryList, putCategoryList } = await import("../../../src/content/categoryLists");
  const { seriesFlag } = await import("../../../src/config/server");

  await ConfigProfile.destroy({ where: {} });
  await run("INSERT INTO config_profiles (id, name, isActive, config, createdAt, updatedAt) VALUES (1, 'P1', 1, '{}', ?, ?)", [AT, AT]);
  for (const [id, type] of GENRES) await run("INSERT INTO genres (id, title, number, alias, censored, type, profileId, createdAt, updatedAt) VALUES (?, ?, 1, ?, 0, ?, 1, ?, ?)", [id, `T ${id}`, id, type, AT, AT]);
  await Genre.update({ title: "touch" }, { where: { id: "none" } });
  const { setChangeCapture } = await import("../../../src/content/catalog/changes");
  await setChangeCapture(sequelize, true);
  for (const [key, list] of Object.entries(LISTS)) await xtreamCache.set(key, list);
  const { startCatalogSnapshot, catalogSnapshot } = await import("../../../src/content/catalog/store");
  await startCatalogSnapshot();
  const snap = catalogSnapshot();
  if (!snap) throw new Error("no snapshot");
  const dir = path.join(here, "catalog");
  for (const f of fs.readdirSync(dir)) if (/^category-\d+\.bin$/.test(f)) fs.rmSync(path.join(dir, f));
  const { dataDir } = await import("../../../src/infra/paths");
  const built = fs.readdirSync(path.join(dataDir, "catalog")).filter((f) => f.endsWith(".bin"));
  if (built.length !== 1) throw new Error(`snapshot files: ${built}`);
  const file = `category-${snap.version}.bin`;
  fs.copyFileSync(path.join(dataDir, "catalog", built[0]), path.join(dir, file));

  const flag = seriesFlag();
  const sqlDate = (ms: number) => new Date(ms).toISOString().replace("T", " ").replace("Z", " +00:00");
  // The handlers' own code (movies.ts, series.ts), then the real overrides and prepared list.
  const nodeList = async (type: "movie" | "series", category: string): Promise<any[]> => {
    const cached = type === "movie" ? await getOrRefreshVodStreams(category) : await getOrRefreshSeriesList(category);
    const normalized = type === "movie"
      ? cached.map((m: any) => ({ ...m, id: String(m.stream_id), screenshot_uri: m.screenshot_uri || m.stream_icon || "" }))
      : cached.map((s: any) => ({
        ...s, id: String(s.series_id), [flag]: 1, screenshot_uri: s.screenshot_uri || s.cover || "",
        description: s.description || s.plot || "", actors: s.actors || s.cast || "", genres_str: s.genres_str || s.genre || "",
      }));
    const getCache = (catId: string) => xtreamCache.get<any[]>(`${type === "movie" ? "vod_streams_" : "series_list_"}${catId}`).then((v) => v ?? []);
    const overridden = await applyPortalItemOverrides(normalized, type, category, getCache, { searching: false });
    const slot = `1:${type}:${category}`, key = `${type === "movie" ? "vod_streams_" : "series_list_"}${category}`;
    putCategoryList(slot, key, overridden);
    const prepared = peekCategoryList(slot, key);
    if (!prepared) throw new Error("prepared list not kept");
    return prepared;
  };

  const cases = [];
  let pageCount = 0;
  for (const s of scenarios) {
    await ContentOverride.destroy({ where: {} });
    for (const o of s.overrides ?? []) {
      await ContentOverride.create({
        item_key: o.key, item_type: o.type ?? o.key.split("_")[0], display_name: o.display_name ?? null, hidden: !!o.hidden,
        target_category_id: o.target ?? null, original_category_id: o.original ?? null, sort_order: o.sort_order ?? null,
      } as any);
    }
    for (const [key, list] of Object.entries(s.rewrite ?? {})) await xtreamCache.set(key, list);
    if (s.expire) {
      await run("UPDATE xtream_cache SET expiresAt = ? WHERE key = ?", [sqlDate(Date.now() - 3_600_000), s.expire]);
      clearXtreamMem();
    }
    const type = s.type ?? "movie";
    const category = s.category ?? "10";
    let list: any[] | null = null;
    if (!s.nodeSkipped) list = await nodeList(type, category);
    const changed = new Set((await rows("SELECT key FROM catalog_changes WHERE tbl = 'list'")).map((r) => String(r.key)));
    const cache = (await rows("SELECT key, value, expiresAt FROM xtream_cache WHERE key GLOB 'vod_streams_*' OR key GLOB 'series_list_*' ORDER BY key"))
      .map((r) => (changed.has(String(r.key)) ? r : { key: r.key, expiresAt: r.expiresAt }));
    const pages = list && !s.rustNone ? (s.pages ?? SHORT).map(([offset, count]) => ({ offset, count, items: list!.slice(offset, offset + count).map((i) => JSON.stringify(i)) })) : [];
    pageCount += pages.length;
    cases.push({
      name: s.name, type, category, now: Date.now(), rustNone: !!s.rustNone || !!s.nodeSkipped,
      tables: {
        content_overrides: await rows("SELECT item_key, item_type, display_name, hidden, target_category_id, original_category_id, sort_order FROM content_overrides ORDER BY rowid"),
        catalog_changes: await rows("SELECT seq, tbl, key FROM catalog_changes WHERE tbl = 'list' ORDER BY seq"),
        xtream_cache: cache,
      },
      length: list && !s.rustNone ? list.length : null,
      pages,
    });
    // Back to the built catalog.
    for (const key of Object.keys(s.rewrite ?? {})) {
      if (LISTS[key]) await xtreamCache.set(key, LISTS[key]);
      else await xtreamCache.delete(key);
    }
    if (s.expire) await xtreamCache.set(s.expire, LISTS[s.expire]);
    await run("DELETE FROM catalog_changes WHERE tbl = 'list' AND seq > ?", [snap.version]);
  }
  const answered = cases.filter((c) => !c.rustNone).length;
  if (cases.length < 14 || pageCount < 40) throw new Error(`${cases.length} scenarios, ${pageCount} pages`);
  const out = path.join(here, "catalog-category.json");
  fs.writeFileSync(out, JSON.stringify({ file, version: snap.version, seriesFlag: flag, cases }) + "\n");
  console.log(`${file}: ${fs.statSync(path.join(dir, file)).size} bytes; catalog-category.json: ${cases.length} cases (${answered} answered), ${pageCount} pages, ${fs.statSync(out).size} bytes`);
  await sequelize.close();
}

main().then(() => process.exit(0), (e) => { console.error(e); process.exit(1); });
