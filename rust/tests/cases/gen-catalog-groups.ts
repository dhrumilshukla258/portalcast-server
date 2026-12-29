// Writes rust/tests/cases/catalog-groups.json: what GET /api/v2/movie-groups and
// /api/v2/series-groups give (src/routes/stalkerV2/movies.ts, series.ts): the provider's
// categories (genres) with the admin's overrides (renamed, hidden, ordered, own categories, what
// a category holds) and "My Library" first, for every kind of stored row. Status and body as
// sent; rust/crates/catalog/src/catalog_groups.rs must give the same, or leave it to Node.
// Run: node scripts/in-temp.mjs rust/tests/cases/gen-catalog-groups.ts
import fs from "fs";
import os from "os";
import path from "path";

process.env.SQLITE_DB_PATH = fs.mkdtempSync(path.join(os.tmpdir(), "pc-gen-catalog-groups-"));
const here = path.dirname(new URL(import.meta.url).pathname.replace(/^\/([A-Za-z]:)/, "$1"));

const AT = "2026-12-04 10:00:00.000 +00:00";
type Genre = { id: string; title?: string | null; number?: number | string | null; alias?: string | null; censored?: number | null; type: string; profileId?: number | null };
type Override = { key: string; display_name?: string | null; hidden?: number | null; sort_order?: number | null; virtual?: number | null; virtual_title?: string | null; holds?: string | null };
type Local = { kind: string; missing?: boolean };
type Scenario = { name: string; active?: number | null; provider?: string; genres: Genre[]; overrides?: Override[]; local?: Local[] };

const g = (id: string, type: string, profileId: number | null = 1, extra: Partial<Genre> = {}): Genre => ({ id, title: `T ${id}`, number: 1, alias: id.toLowerCase(), censored: 0, type, profileId, ...extra });
const BOTH = [g("1_movie_10", "movie"), g("1_movie_11", "movie"), g("1_series_10", "series"), g("1_series_12", "series")];

const scenarios: Scenario[] = [
  { name: "plain", active: 1, genres: BOTH },
  { name: "xtream", active: 1, provider: "xtream", genres: BOTH },
  { name: "no categories", active: 1, genres: [g("1_channel_1", "channel")] },
  { name: "other profile only", active: 2, genres: BOTH },
  { name: "no active profile", active: null, genres: [...BOTH, g("2_movie_20", "movie", 2), g("movie_30", "movie", null)] },
  { name: "id forms", active: 1, genres: [g("1_movie_5", "movie"), g("movie_6", "movie"), g("7", "movie"), g("12_movie_8", "movie"), g("1_series_9", "movie"), g("x_movie_1", "movie"), g("1_movie_", "movie")] },
  { name: "odd values", active: 1, genres: [g("1_movie_1", "movie", 1, { title: null, number: null, alias: null, censored: null }), g("1_movie_2", "movie", 1, { title: 'Zoë "Q" </script> 日本', number: "07", censored: 1 }), g("1_movie_3", "movie", 1, { number: -4 })] },
  { name: "big number", active: 1, genres: [g("1_movie_1", "movie", 1, { number: 9007199254740993 as any })] },
  { name: "fraction", active: 1, genres: [g("1_movie_1", "movie", 1, { number: 1.5 })] },
  { name: "renamed and hidden", active: 1, genres: BOTH, overrides: [{ key: "p1:movie_10", display_name: "Mine" }, { key: "p1:movie_11", hidden: 1 }, { key: "p1:series_12", display_name: "" }] },
  { name: "old overrides", active: 1, genres: BOTH, overrides: [{ key: "movie_10", display_name: "Old" }, { key: "movie_11", display_name: "Old 11" }, { key: "p1:movie_11", display_name: "Own 11" }, { key: "p2:movie_10", display_name: "Other" }] },
  { name: "old overrides, no profile", active: null, genres: BOTH, overrides: [{ key: "movie_10", display_name: "Old" }, { key: "p1:movie_11", hidden: 1 }] },
  { name: "ordered", active: 1, genres: [g("1_movie_1", "movie"), g("1_movie_2", "movie"), g("1_movie_3", "movie"), g("1_movie_4", "movie")], overrides: [{ key: "p1:movie_3", sort_order: 0 }, { key: "p1:movie_1", sort_order: 5 }, { key: "p1:movie_4", sort_order: 5 }, { key: "p1:movie_2", hidden: 1, sort_order: -1 }] },
  { name: "own categories", active: 1, genres: BOTH, overrides: [{ key: "p1:movie_v1", virtual: 1, virtual_title: "Picks" }, { key: "movie_v2", virtual: 1, virtual_title: null, sort_order: 2 }, { key: "p1:movie_v3", virtual: 1, virtual_title: "Own v3", sort_order: 1 }, { key: "movie_v3", virtual: 1, virtual_title: "Old v3" }, { key: "p2:movie_v4", virtual: 1, virtual_title: "Other" }, { key: "p1:series_v5", virtual: 1, virtual_title: "Shows" }] },
  { name: "own category, old first", active: 1, genres: BOTH, overrides: [{ key: "movie_v3", virtual: 1, virtual_title: "Old v3" }, { key: "p1:movie_v3", virtual: 1, virtual_title: "Own v3" }] },
  { name: "own category, same id", active: 1, genres: BOTH, overrides: [{ key: "p1:movie_10", virtual: 1, virtual_title: "V", sort_order: 9 }, { key: "p1:movie_11", sort_order: 1 }] },
  { name: "holds", active: 1, genres: BOTH, overrides: [{ key: "p1:vod_10", holds: "series" }, { key: "p1:vod_11", holds: "both" }, { key: "p1:vod_12", holds: "movie" }, { key: "p2:vod_11", holds: "series" }, { key: "p1:vod_v1", holds: "series" }, { key: "p1:movie_v1", virtual: 1, virtual_title: "V" }] },
  { name: "holds, odd keys", active: 1, genres: BOTH, overrides: [{ key: "P1:VOD_10", holds: "series" }, { key: "p1:vodX11", holds: "series" }, { key: "p1:vod_12", holds: "Movie" }] },
  { name: "holds, no profile", active: null, genres: BOTH, overrides: [{ key: "p1:vod_10", holds: "series" }] },
  { name: "my library", active: 1, genres: BOTH, local: [{ kind: "movie" }, { kind: "series", missing: true }] },
  { name: "my library both", active: 1, genres: BOTH, local: [{ kind: "series" }, { kind: "movie" }] },
];

async function main() {
  const { initDB, sequelize } = await import("../../../src/db");
  await initDB();
  const Hapi = await import("@hapi/hapi");
  const { movieRoutes } = await import("../../../src/routes/stalkerV2/movies");
  const { seriesRoutes } = await import("../../../src/routes/stalkerV2/series");
  const { initialConfig } = await import("../../../src/config/server");
  const PATHS = ["/api/v2/movie-groups", "/api/v2/series-groups"];
  const server = Hapi.server();
  server.route([...movieRoutes, ...seriesRoutes].filter((r) => r.method === "GET" && PATHS.includes(r.path)));
  const run = (sql: string, replacements: unknown[] = []) => sequelize.query(sql, { replacements });
  const { ConfigProfile } = await import("../../../src/models/ConfigProfile");
  const { Genre } = await import("../../../src/models/Genre");
  const { GenreOverride } = await import("../../../src/models/GenreOverride");
  const cases = [];
  for (const s of scenarios) {
    // Through the models where Node keeps memos cleared by their hooks.
    await ConfigProfile.destroy({ where: {} });
    await Genre.destroy({ where: {} });
    await GenreOverride.destroy({ where: {} });
    await run("DELETE FROM local_items");
    for (const id of [1, 2]) {
      await run("INSERT INTO config_profiles (id, name, isActive, config, createdAt, updatedAt) VALUES (?, ?, ?, '{}', ?, ?)", [id, `P${id}`, s.active === id ? 1 : 0, AT, AT]);
    }
    await ConfigProfile.update({ name: "touch" }, { where: { id: 99 } }); // clears the active-profile memo
    for (const x of s.genres) {
      await run("INSERT INTO genres (id, title, number, alias, censored, type, profileId, createdAt, updatedAt) VALUES (?, ?, ?, ?, ?, ?, ?, ?, ?)", [x.id, x.title ?? null, x.number ?? null, x.alias ?? null, x.censored ?? null, x.type, x.profileId ?? null, AT, AT]);
    }
    await Genre.update({ title: "touch" }, { where: { id: "none" } }); // clears the genres memo
    for (const o of s.overrides ?? []) {
      await run("INSERT INTO genre_overrides (genre_key, display_name, hidden, sort_order, virtual, virtual_title, holds, createdAt, updatedAt) VALUES (?, ?, ?, ?, ?, ?, ?, ?, ?)", [o.key, o.display_name ?? null, o.hidden ?? 0, o.sort_order ?? null, o.virtual ?? 0, o.virtual_title ?? null, o.holds ?? null, AT, AT]);
    }
    await GenreOverride.update({ display_name: "touch" }, { where: { genre_key: "none" } }); // overrides generation
    for (const l of s.local ?? []) {
      await run("INSERT INTO local_items (kind, name, missingSince, createdAt, updatedAt) VALUES (?, 'x', ?, ?, ?)", [l.kind, l.missing ? AT : null, AT, AT]);
    }
    initialConfig.providerType = (s.provider ?? "stalker") as any;
    const answers: Record<string, { status: number; body: string; location?: string }> = {};
    for (const p of PATHS) {
      const res = await server.inject({ method: "GET", url: p });
      answers[p] = { status: res.statusCode, body: res.payload, ...(res.headers.location ? { location: String(res.headers.location) } : {}) };
    }
    cases.push({ ...s, at: AT, answers });
  }
  fs.writeFileSync(path.join(here, "catalog-groups.json"), JSON.stringify({ cases }, null, 1) + "\n");
  console.log(`${cases.length} cases`);
}

main().then(() => process.exit(0), (e) => { console.error(e); process.exit(1); });
