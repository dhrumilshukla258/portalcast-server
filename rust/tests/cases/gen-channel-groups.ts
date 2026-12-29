// Writes rust/tests/cases/channel-groups.json: what GET /api/v2/groups gives
// (src/routes/stalkerV2/channels.ts): the provider's Live TV groups (genres of type channel),
// only those the profile's config lists (initialConfig.groups, `shown`), with the admin's
// overrides (renamed, hidden, ordered, own categories), for every kind of stored row. Status
// and body as sent; rust/crates/catalog/src/catalog_groups.rs channel_groups must give the same, or leave it
// to Node. Run: node scripts/in-temp.mjs rust/tests/cases/gen-channel-groups.ts
import fs from "fs";
import os from "os";
import path from "path";

process.env.SQLITE_DB_PATH = fs.mkdtempSync(path.join(os.tmpdir(), "pc-gen-channel-groups-"));
const here = path.dirname(new URL(import.meta.url).pathname.replace(/^\/([A-Za-z]:)/, "$1"));

const AT = "2026-12-04 10:00:00.000 +00:00";
type Genre = { id: string; title?: string | null; number?: number | string | null; alias?: string | null; censored?: number | null; type: string; profileId?: number | null };
type Override = { key: string; display_name?: string | null; hidden?: number | null; sort_order?: number | null; virtual?: number | null; virtual_title?: string | null; holds?: string | null };
type Scenario = { name: string; active?: number | null; shown?: unknown[]; genres: Genre[]; overrides?: Override[] };

const g = (id: string, profileId: number | null = 1, extra: Partial<Genre> = {}): Genre => ({ id, title: `T ${id}`, number: 1, alias: id.toLowerCase(), censored: 0, type: "channel", profileId, ...extra });
const FOUR = [g("1_channel_10"), g("1_channel_11"), g("1_channel_12", 1, { title: "News" }), g("1_channel_13", 1, { title: null })];

const scenarios: Scenario[] = [
  { name: "plain", active: 1, genres: FOUR },
  { name: "no groups", active: 1, genres: [{ ...g("1_movie_1"), type: "movie" }] },
  { name: "other profile only", active: 2, genres: FOUR },
  { name: "no active profile", active: null, genres: [...FOUR, g("2_channel_20", 2), g("channel_30", null)] },
  { name: "shown", active: 1, shown: ["News", "T 1_channel_10", "Missing"], genres: FOUR },
  { name: "shown none match", active: 1, shown: ["Missing"], genres: FOUR },
  { name: "shown null", active: 1, shown: [null], genres: FOUR },
  { name: "shown, renamed", active: 1, shown: ["News"], genres: FOUR, overrides: [{ key: "p1:channel_12", display_name: "Headlines" }, { key: "p1:channel_10", display_name: "News" }] },
  { name: "shown, own category", active: 1, shown: ["News"], genres: FOUR, overrides: [{ key: "p1:channel_v1", virtual: 1, virtual_title: "Picks", sort_order: 0 }] },
  { name: "id forms", active: 1, genres: [g("1_channel_5"), g("channel_6"), g("7"), g("12_channel_8"), g("1_movie_9"), g("x_channel_1"), g("1_channel_")] },
  { name: "odd values", active: 1, genres: [g("1_channel_1", 1, { title: null, number: null, alias: null, censored: null }), g("1_channel_2", 1, { title: 'Zoë "Q" </script> 日本', number: "07", censored: 1 }), g("1_channel_3", 1, { number: -4 })] },
  { name: "big number", active: 1, genres: [g("1_channel_1", 1, { number: 9007199254740993 as any })] },
  { name: "fraction", active: 1, genres: [g("1_channel_1", 1, { number: 1.5 })] },
  { name: "renamed and hidden", active: 1, genres: FOUR, overrides: [{ key: "p1:channel_10", display_name: "Mine" }, { key: "p1:channel_11", hidden: 1 }, { key: "p1:channel_12", display_name: "" }] },
  { name: "old overrides", active: 1, genres: FOUR, overrides: [{ key: "channel_10", display_name: "Old" }, { key: "channel_11", display_name: "Old 11" }, { key: "p1:channel_11", display_name: "Own 11" }, { key: "p2:channel_10", display_name: "Other" }] },
  { name: "old overrides, no profile", active: null, genres: FOUR, overrides: [{ key: "channel_10", display_name: "Old" }, { key: "p1:channel_11", hidden: 1 }] },
  { name: "ordered", active: 1, genres: FOUR, overrides: [{ key: "p1:channel_12", sort_order: 0 }, { key: "p1:channel_10", sort_order: 5 }, { key: "p1:channel_13", sort_order: 5 }, { key: "p1:channel_11", hidden: 1, sort_order: -1 }] },
  { name: "own categories", active: 1, genres: FOUR, overrides: [{ key: "p1:channel_v1", virtual: 1, virtual_title: "Picks" }, { key: "channel_v2", virtual: 1, virtual_title: null, sort_order: 2 }, { key: "p1:channel_v3", virtual: 1, virtual_title: "Own v3", sort_order: 1 }, { key: "channel_v3", virtual: 1, virtual_title: "Old v3" }, { key: "p2:channel_v4", virtual: 1, virtual_title: "Other" }, { key: "p1:movie_v5", virtual: 1, virtual_title: "Films" }] },
  { name: "movie overrides ignored", active: 1, genres: FOUR, overrides: [{ key: "p1:movie_10", display_name: "Film", hidden: 1 }, { key: "p1:vod_10", holds: "series" }] },
];

async function main() {
  const { initDB, sequelize } = await import("../../../src/db");
  await initDB();
  const Hapi = await import("@hapi/hapi");
  const { channelRoutes } = await import("../../../src/routes/stalkerV2/channels");
  const { initialConfig } = await import("../../../src/config/server");
  const PATH = "/api/v2/groups";
  const server = Hapi.server();
  server.route(channelRoutes.filter((r) => r.method === "GET" && r.path === PATH));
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
    initialConfig.groups = (s.shown ?? []) as any;
    const res = await server.inject({ method: "GET", url: PATH });
    const answer = { status: res.statusCode, body: res.payload, ...(res.headers.location ? { location: String(res.headers.location) } : {}) };
    // Every group as stored, for Admin.
    const whole = await server.inject({ method: "GET", url: `${PATH}?all=true` });
    const all = { status: whole.statusCode, body: whole.payload, ...(whole.headers.location ? { location: String(whole.headers.location) } : {}) };
    cases.push({ ...s, shown: s.shown ?? [], at: AT, answer, all });
  }
  fs.writeFileSync(path.join(here, "channel-groups.json"), JSON.stringify({ cases }, null, 1) + "\n");
  console.log(`${cases.length} cases`);
}

main().then(() => process.exit(0), (e) => { console.error(e); process.exit(1); });
