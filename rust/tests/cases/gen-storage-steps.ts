// Writes rust/tests/cases/storage-steps.json: what Node's start (src/server.ts: initDB, the settings, the set-up note,
// the default profile, sealed credentials, the storage steps, the active profile's id range, category overrides per
// profile) leaves of a database of each released version, of a new install and of some odd ones. Per case: the
// tables' SQL and rows before, and what is different after. rust/src/start_up.rs must leave the same.
//
// The SQL of a released version is made by that version's own initDB, taken from its git tag into a temporary folder
// (`git archive`, no checkout). Each case runs in a process of its own, because Node opens one database per process.
// Values that differ from run to run are recorded as they read: packed cache values unpacked ({ packed }), a config
// opened ({ opened }).
//
// Nothing leaves this process: the network is shut before anything of src/ is loaded. Invented names only.
// Run: node scripts/in-temp.mjs rust/tests/cases/gen-storage-steps.ts   (needs the tags: git fetch --tags)
import "./provider-stand-in"; // first: from here on no connection leaves this machine
import { execFileSync, spawnSync } from "child_process";
import fs from "fs";
import { createRequire } from "module";
import os from "os";
import path from "path";
import { pathToFileURL } from "url";
import zlib from "zlib";

const here = path.dirname(new URL(import.meta.url).pathname.replace(/^\/([A-Za-z]:)/, "$1"));
const root = path.resolve(here, "../../..");
const SECRET = "test-secret-for-the-storage-steps-cases-only-0123456789";
const VERSIONS = ["1.0.0", "1.1.0", "1.2.0", "1.3.0", "1.4.0", "1.5.0", "1.6.0", "1.6.1"];
const STEPS = [
  "episode-index", "trailer-keys", "dead-cache-keys", "raw-tmdb-answers", "expired-page-answers", "unused-tables",
  "compress-cache", "people", "unique-tags", "unique-credits", "merge-name-only-people", "vacuum",
];

type Row = Record<string, any>;
type Tables = Record<string, Row[]>;
interface Case { name: string; version: string | null; sql?: string[]; rows?: Tables; without?: string[] }

// ---- rows ------------------------------------------------------------------------------------
const RealDate = Date;
const NOW = RealDate.UTC(2026, 11, 22, 10, 0, 0, 250);
const at = (day: number, hour = 0) => new RealDate(RealDate.UTC(2026, 11, day, hour, 0, 0, 0)).toISOString().replace("T", " ").replace("Z", " +00:00");
const dated = (row: Row, day = 1): Row => ({ ...row, createdAt: at(day), updatedAt: at(day) });
const PORTAL = {
  hostname: "portal-one.invalid", port: 8080, https: false, contextPath: "stalker_portal", mac: "00:1A:79:0A:0B:4F", stbType: "MAG254", groups: ["News"], proxy: false, tokens: [],
  playCensored: false, providerType: "stalker", username: "one", password: "word-one",
};
const XTREAM = { ...PORTAL, hostname: "xtream-two.invalid", mac: "", providerType: "xtream", username: "two", password: "word two&" };
const long = (what: string) => JSON.stringify([{ id: "1", name: `${what} é 😀`, about: "lorem ipsum ".repeat(180) }]);

/** What every version may hold; a column or table it does not have yet is left out. */
function usual(version: string): Tables {
  const [major, minor] = version.split(".").map(Number);
  const isAtLeast = (m: number) => major > 1 || minor >= m;
  const title = (id: string, more: Row): Row => dated({
    id, type: id.split("_")[0], name: `Title ${id}`, poster: null, year: "2020", source: "none", enrichedAt: at(2), groupKey: id, isRepresentative: 1, ...more,
  });
  const cache = (key: string, value: unknown, expiresAt: string | null = at(30)): Row => ({ key, value: typeof value === "string" ? value : JSON.stringify(value), expiresAt });
  const sealed = isAtLeast(1); // and the storage steps have run
  return {
    users: [dated({ id: 1, email: "owner@example.invalid", name: "Owner", role: "admin", isActive: 1, passwordHash: "h", salt: "s" }), dated({ id: 2, email: "viewer@example.invalid", name: "Viewer", role: "user", isActive: 1 })],
    config_profiles: [
      dated({ id: 1, name: "One", description: "the first", config: { sealed, config: PORTAL }, isActive: 1, isEnabled: 1 }),
      dated({ id: 2, name: "Two", description: null, config: { sealed, config: XTREAM }, isActive: 0, isEnabled: 1 }),
    ],
    system_config: [
      dated({ key: "setting:rateLimitMax", value: '{"v":300}' }),
      dated({ key: "epg_empty_1", value: '{"v":true}' }),
      ...(isAtLeast(1) ? [dated({ key: "storage_migrations", value: JSON.stringify(STEPS) })] : []),
      ...(isAtLeast(5) ? [dated({ key: "profile_id_slots", value: '{"1":0,"2":1}' })] : []),
      ...(isAtLeast(6) ? [dated({ key: "genre_overrides_per_profile", value: "true" }), dated({ key: "setupDone", value: '{"v":true}' })] : []),
    ],
    tokens: [dated({ token: "a-token", isValid: 1 })],
    channels: [dated({ id: "10", name: "News One", cmd: "ffrt http://portal-one.invalid/10", tv_genre_id: "5", number: 1, profileId: 1 })],
    genres: [dated({ id: "5", title: "News", number: 1, alias: "news", censored: 0, type: "channel", profileId: 1 })],
    genre_overrides: [
      dated({ genre_key: isAtLeast(6) ? "p1:movie_42" : "movie_42", display_name: "Films", hidden: 0, sort_order: 3, virtual: 0 }),
      dated({ genre_key: isAtLeast(6) ? "p1:channel_5" : "channel_5", display_name: null, hidden: 1, sort_order: null, virtual: 0 }),
      dated({ genre_key: isAtLeast(6) ? "p1:movie_v1" : "movie_v1", display_name: null, hidden: 0, sort_order: 1, virtual: 1, virtual_title: "Mine" }),
    ],
    content_overrides: [dated({ item_key: "movie_1", item_type: "movie", display_name: "Renamed", hidden: 0, target_category_id: "v1", original_category_id: "42" })],
    content_meta: [
      // Two copies of one title; before the steps the wrong one is shown.
      title("movie_1", { tmdbId: 101, source: "tmdb", groupKey: "movie:101", isRepresentative: +sealed, portalCategoryId: "42" }),
      title("movie_2", { groupKey: "movie:101", isRepresentative: +!sealed, poster: "http://pictures.invalid/2.jpg" }),
      title("movie_3", { enrichedAt: null, isRepresentative: sealed ? 1 : null }),
      title("movie_4", { groupKey: null, isRepresentative: +!sealed }),
      title("series_7", { tmdbId: 707, source: "tmdb", groupKey: "series:707" }),
      title("series_L4", { portalCategoryId: "local" }),
    ],
    content_genres: [
      { contentId: "movie_1", value: "Drama", isRepresentative: +sealed }, { contentId: "movie_2", value: "Drama", isRepresentative: +!sealed },
      ...(isAtLeast(1) ? [] : [{ contentId: "movie_1", value: "Drama", isRepresentative: 0 }, { contentId: "movie_1", value: "Comedy", isRepresentative: 0 }, { contentId: "movie_1", value: "Drama", isRepresentative: 1 }]),
    ],
    content_countries: [{ contentId: "series_7", value: "NO", isRepresentative: 1 }, ...(isAtLeast(1) ? [] : [{ contentId: "series_7", value: "NO", isRepresentative: 1 }])],
    content_themes: [{ contentId: "series_7", value: "Space", isRepresentative: 1 }],
    xtream_cache: [
      cache("vod_streams_1", long("list")), cache("series_list_1", "[]"), cache("series_info_7", { episodes: {} }),
      ...(isAtLeast(1) ? [] : [
        cache("ep_info_900", { movieId: "7", seriesNum: 1 }), cache("ep_info_901", { movieId: 7, seriesNum: "2" }), cache("ep_info_0901", { movieId: 8, seriesNum: 9 }), cache("ep_info_902", { movieId: 7 }),
        cache("ep_info_903", { seriesNum: 4 }), cache("ep_info_904", "no json"), cache("ep_info_9x", { movieId: 7, seriesNum: 5 }), cache("ep_info_x", { movieId: 7 }),
        cache("vod_cmd_1", "x"), cache("ep_cmd_1", "x"), cache("vod_info_1", { a: 1 }),
        cache("tmdb_movie_1", { trailerKey: "trailer-one", title: "One" }), cache("tmdb_web_movie_1", { trailerKey: "not this" }),
        cache("tmdb_movie_2", { title: "no trailer" }), cache("tmdb_web_movie_2", { trailerKey: "trailer-two" }), cache("tmdb_movie_3", { trailerKey: "trailer-three" }),
        cache("tmdb_movie_4", { _not_found: true }), cache("tmdb_movie_99", { title: "of no title" }), cache("tmdb_movie_1x", { title: "odd" }),
        cache("tmdb_tv_7", { trailerKey: "trailer-seven" }), cache("tmdb_tv_season_7_7", { episodes: [] }), cache("tmdb_web_series_7", "not json"), cache("tmdb_tv_long", long("answer")),
        { key: "tmdb_local_1", value: null, expiresAt: null },
      ]),
    ],
    content_cache: [
      dated({ cacheKey: "old", profileId: 1, response: "{}", expiresAt: at(3) }), dated({ cacheKey: "today", profileId: 1, response: "{}", expiresAt: at(22, 12) }), dated({ cacheKey: "later", profileId: 1, response: "{}", expiresAt: at(25) }),
    ],
    user_progress: [
      dated({ userId: 1, profileId: 1, mediaId: "movie_1", progress: 0.5, completed: 0, meta: '{"name":"One"}' }), dated({ userId: 2, profileId: 1, mediaId: "series_7", progress: 1, completed: 1, meta: null }),
    ],
    user_list: [{ userId: 2, profileId: 1, contentId: "movie_1", addedAt: 1700000000 }],
    people: [{ id: 1, tmdbPersonId: 11, name: "Ada Example", photo: "/a.jpg" }],
    title_people: [{ titleKey: "movie:101", personId: 1, kind: "cast", role: "Self", sortOrder: 0 }],
    episode_index: isAtLeast(1) ? [{ episodeId: 900, seriesId: 7, episode: 1 }] : [],
    stream_failures: [dated({ id: 1, profileId: 1, itemType: "movie", itemId: "9", title: "Nine", failureCount: 2, attemptTokens: "[]" })],
    security_events: [{ id: 1, kind: "login_failed", ip: "192.0.2.1", createdAt: at(2) }],
    refresh_tokens: [dated({ tokenHash: "hash", userId: 1, family: "f", expiresAt: at(30) })],
  };
}

const CAST = "CREATE TABLE `content_people` (`id` INTEGER PRIMARY KEY AUTOINCREMENT, `contentId` VARCHAR(255), `kind` VARCHAR(255), `name` VARCHAR(255), `role` VARCHAR(255), `sortOrder` INTEGER, `tmdbPersonId` INTEGER, `photo` VARCHAR(255))";
const credit = (contentId: string, name: string, tmdbPersonId: number | null, sortOrder: number, role: string | null = null, photo: string | null = null): Row => ({ contentId, kind: "cast", name, role, sortOrder, tmdbPersonId, photo });
const setConfig = (rows: Tables, key: string, value: string | null): Tables => ({
  ...rows, system_config: [...rows.system_config.filter((r) => r.key !== key), ...(value === null ? [] : [dated({ key, value })])],
});

function cases(): Case[] {
  const first = usual("1.0.0"), last = usual("1.6.1");
  return [
    ...VERSIONS.map((version) => ({ name: `a database of ${version}`, version, rows: usual(version) })),
    { name: "a new install", version: null },
    // Kept between two releases: cast lists per copy, tables nobody reads, credits given twice.
    {
      name: "cast lists of each copy", version: "1.0.0",
      sql: [
        CAST, "CREATE INDEX `content_people_content_id` ON `content_people` (`contentId`)",
        "CREATE TABLE `content_meta_backup` (`id` VARCHAR(255) PRIMARY KEY, `name` VARCHAR(255))", "CREATE TABLE `strm_movies` (`id` INTEGER PRIMARY KEY)", "CREATE TABLE `strm_series` (`id` INTEGER PRIMARY KEY)",
      ],
      rows: {
        ...first,
        content_meta_backup: [{ id: "movie_1", name: "One" }], strm_movies: [{ id: 1 }],
        content_people: [
          credit("movie_1", "Ada Old", 11, 0, "Self", "https://image.tmdb.org/t/p/w185/old.jpg"), credit("movie_1", "Bo Sample", 12, 1, null, "http://pictures.invalid/bo.jpg"),
          credit("movie_2", "Cy Local", null, 0, "Guest"), credit("series_7", "Ada Example", 11, 0, "Captain", "https://image.tmdb.org/t/p/w185/new.jpg"),
          // The full name of one TMDB person; a name of one word; a name of two TMDB persons.
          credit("series_L4", "Bo Sample", null, 0, "Pilot"), credit("series_L4", "Mono", null, 1), credit("series_L4", "Dee Double", null, 2, null, "/d.jpg"),
          credit("series_7", "Mono", 13, 1), credit("series_7", "Dee Double", 14, 2), credit("movie_3", "Dee Double", 15, 0), credit("movie_gone", "Of No Title", 16, 0),
        ],
        people: [], title_people: [],
      },
    },
    { name: "progress from before profiles", version: "1.0.0", without: ["user_progress"], sql: ["CREATE TABLE `user_progress` (`userId` INTEGER NOT NULL, `mediaId` VARCHAR(255) NOT NULL, `progress` FLOAT, PRIMARY KEY (`userId`, `mediaId`))"], rows: first },
    { name: "half of the steps done", version: "1.1.0", rows: { ...setConfig(last, "storage_migrations", JSON.stringify([...STEPS.slice(0, 6), "a-later-one"])), title_people: usual("1.1.0").title_people } },
    { name: "a done one again", version: "1.6.1", rows: last },
    { name: "no profile is active", version: "1.5.0", rows: { ...usual("1.5.0"), config_profiles: usual("1.5.0").config_profiles.map((r) => ({ ...r, isActive: 0 })) } },
    {
      name: "an active profile without a range", version: "1.6.1",
      rows: { ...setConfig(setConfig(last, "profile_id_slots", '{"2":0,"7":4}'), "epg_empty_1", '{"v":true}'), epg_cache: [dated({ id: 1, timestamp: at(2), data: "[]", profileId: 1 }), dated({ id: 2, timestamp: at(2), data: "[]", profileId: 2 })] },
    },
    {
      name: "overrides of both kinds", version: "1.6.1",
      rows: { ...setConfig(last, "genre_overrides_per_profile", null), genre_overrides: [
        dated({ genre_key: "movie_42", display_name: "Old", hidden: 1, sort_order: 9, virtual: 0 }), dated({ genre_key: "p1:movie_42", display_name: "Own", hidden: 0, sort_order: 1, virtual: 0, holds: "movie" }),
        dated({ genre_key: "series_8", display_name: "Shows", hidden: 0, sort_order: 2, virtual: 0, holds: "series" }), dated({ genre_key: "p2:movie_42", display_name: "Of two", hidden: 0, sort_order: 1, virtual: 0 }),
      ] },
    },
    { name: "no profile at all", version: "1.6.1", rows: { ...setConfig(last, "profile_id_slots", null), config_profiles: [] } },
  ];
}

// ---- in a process of its own -------------------------------------------------------------------
async function schemaOf(folder: string, out: string) {
  const { initDB, sequelize } = await import(pathToFileURL(path.join(folder, "src/db/index.ts")).href);
  // Twice: some index steps run before their tables exist.
  await initDB();
  await initDB();
  const [rows] = await sequelize.query("SELECT sql FROM sqlite_master WHERE sql IS NOT NULL AND name NOT LIKE 'sqlite_%' ORDER BY CASE type WHEN 'table' THEN 0 ELSE 1 END, tbl_name, name");
  fs.writeFileSync(out, JSON.stringify((rows as Row[]).map((r) => r.sql)));
}

async function start(c: Case, sql: string[], out: string) {
  class StoodDate extends RealDate {
    constructor(...args: any[]) { if (args.length) super(...(args as [any])); else super(NOW); }
    static now() { return NOW; }
  }
  globalThis.Date = StoodDate as DateConstructor;
  const { initDB, sequelize } = await import("../../../src/db");
  const { runStorageMigrations } = await import("../../../src/db/storageMigrations");
  const { loadSettings } = await import("../../../src/config/settings");
  const { noteSetup } = await import("../../../src/routes/account/setup");
  const server = await import("../../../src/config/server");
  const { moveGenreOverridesToProfile } = await import("../../../src/content/overrides");
  const { encryptConfig, decryptConfig, hasPlainCredentials } = await import("../../../src/config/providerSecrets");

  const q = async (text: string, replacements: any[] = []) => (await sequelize.query(text, { replacements }))[0] as Row[];
  const names = async () => (await q("SELECT name FROM sqlite_master WHERE type = 'table' AND name NOT LIKE 'sqlite_%' ORDER BY name")).map((r) => r.name as string);
  const value = (table: string, column: string, v: any): any => {
    if (Buffer.isBuffer(v)) return { packed: zlib.inflateSync(v).toString("utf8") };
    if (table !== "config_profiles" || column !== "config" || v === null) return v;
    return { opened: decryptConfig(v), plain: hasPlainCredentials(v) };
  };
  const dump = async () => {
    const all: Tables = {};
    for (const table of await names()) {
      const order = table === "title_people" ? "titleKey, kind, personId, role" : "rowid";
      const rows = await q(`SELECT * FROM \`${table}\` ORDER BY ${order}`);
      // Only what is there: a column without a value is left out.
      all[table] = rows.map((r) => Object.fromEntries(Object.entries(r).filter(([, v]) => v !== null).map(([k, v]) => [k, value(table, k, v)])));
    }
    return all;
  };
  /** Per table its columns, whatever their order, and its indexes. */
  const shape = async () => {
    const all: Record<string, string[]> = {};
    for (const table of await names()) {
      const columns = (await q(`PRAGMA table_info(\`${table}\`)`)).map((r) => `${r.name} ${r.type} ${r.notnull} ${r.dflt_value} ${r.pk}`);
      const indexes = (await q("SELECT sql FROM sqlite_master WHERE type = 'index' AND tbl_name = ? AND sql IS NOT NULL", [table])).map((r) => r.sql as string);
      all[table] = [...columns.sort(), ...indexes.sort()];
    }
    return all;
  };

  for (const text of sql) await q(text);
  await q("PRAGMA foreign_keys=OFF"); // the tables come in the order of their names
  for (const table of await names()) {
    const known = new Set((await q(`PRAGMA table_info(\`${table}\`)`)).map((r) => r.name));
    for (const given of c.rows?.[table] ?? []) {
      const row = { ...given };
      if (table === "config_profiles") row.config = JSON.stringify(row.config.sealed ? encryptConfig(row.config.config) : row.config.config);
      const keys = Object.keys(row).filter((k) => known.has(k));
      await q(`INSERT INTO \`${table}\` (${keys.map((k) => `\`${k}\``).join(", ")}) VALUES (${keys.map(() => "?").join(", ")})`, keys.map((k) => row[k]));
    }
  }
  await q("PRAGMA foreign_keys=ON");
  const raw = async () => {
    const all: Tables = {};
    for (const table of await names()) all[table] = (await q(`SELECT * FROM \`${table}\` ORDER BY rowid`)).map((r) => Object.fromEntries(Object.entries(r).filter(([, v]) => v !== null)));
    return all;
  };
  const before = await raw();
  const known = await dump();

  const node = async () => {
    await initDB();
    await loadSettings();
    await noteSetup();
    await server.migrateToProfiles();
    await server.encryptStoredCredentials();
    await runStorageMigrations(sequelize);
    await server.loadActiveProfileFromDB();
    await moveGenreOverridesToProfile();
  };
  await node();
  // The first start of a new install leaves some indexes to the second.
  if (!c.version) await node();
  const now = await dump();
  const after: Tables = {};
  for (const [table, rows] of Object.entries(now)) if (JSON.stringify(rows) !== JSON.stringify(known[table] ?? [])) after[table] = rows;
  const gone = Object.keys(known).filter((table) => !(table in now));
  fs.writeFileSync(out, JSON.stringify({ before, after, gone, shape: await shape() }));
}

// ---- all of them -------------------------------------------------------------------------------
function main() {
  const work = fs.mkdtempSync(path.join(process.env.PC_GEN_FOLDER ?? os.tmpdir(), "pc-gen-storage-steps-"));
  const environment = Object.fromEntries(Object.entries(process.env).filter(([k]) => !/^(ADMIN|SMTP|FRONT|RUST|PORTALCAST|STALKER|TLS|DATABASE|PLAY)_|^NODE_ENV$/.test(k)));
  const run = (cwd: string, folder: string, args: string[]) => {
    fs.mkdirSync(folder, { recursive: true });
    const env = { ...environment, SQLITE_DB_PATH: folder, JWT_SECRET: SECRET, DOTENV_CONFIG_PATH: path.join(folder, "none") };
    const done = spawnSync(process.execPath, [...process.execArgv, new URL(import.meta.url).pathname.replace(/^\/([A-Za-z]:)/, "$1"), ...args], { cwd, env, encoding: "utf8" });
    if (done.status !== 0) throw new Error(`${args.join(" ")}: ${done.stdout}\n${done.stderr}`);
    fs.writeFileSync(path.join(folder, "log.txt"), done.stdout + done.stderr);
  };
  const modules = path.dirname(path.dirname(createRequire(import.meta.url).resolve("sequelize/package.json")));
  const schemas: Record<string, string[]> = {};
  for (const version of VERSIONS) {
    const old = path.join(work, `v${version}`);
    fs.mkdirSync(old);
    const tar = execFileSync("git", ["archive", `v${version}`, "src", "tsconfig.json", "package.json"], { cwd: process.env.PC_GEN_REPO ?? root, maxBuffer: 1 << 30 });
    execFileSync("tar", ["-xf", "-"], { cwd: old, input: tar });
    fs.symlinkSync(modules, path.join(old, "node_modules"), "junction");
    const out = path.join(old, "schema.json");
    run(old, path.join(old, "data"), ["schema", old, out]);
    schemas[version] = JSON.parse(fs.readFileSync(out, "utf8"));
  }
  let final: Record<string, string[]> = {};
  const all = cases();
  const recorded = all.map((c, i) => {
    const folder = path.join(work, `case-${i}`);
    const sql = [...(c.version ? schemas[c.version] : []).filter((s) => !c.without?.some((t) => s.startsWith(`CREATE TABLE \`${t}\``))), ...(c.sql ?? [])];
    fs.mkdirSync(folder);
    fs.writeFileSync(path.join(folder, "case.json"), JSON.stringify({ c, sql }));
    run(root, path.join(folder, "data"), ["start", path.join(folder, "case.json"), path.join(folder, "out.json")]);
    return { c, made: JSON.parse(fs.readFileSync(path.join(folder, "out.json"), "utf8")) };
  });
  // A new install's tables are what every other ends with; what a case has otherwise is said there.
  final = recorded.find((r) => !r.c.version)!.made.shape;
  const list = recorded.map(({ c, made }) => {
    const other = Object.fromEntries(Object.entries(made.shape as Record<string, string[]>).filter(([t, s]) => JSON.stringify(s) !== JSON.stringify(final[t])));
    return { name: c.name, version: c.version, without: c.without ?? [], sql: c.sql ?? [], before: made.before, after: made.after, gone: made.gone, shape: other };
  });
  // A version with the tables of the one before names that one.
  const told = Object.fromEntries(VERSIONS.map((v, i) => [v, VERSIONS.slice(0, i).find((o) => JSON.stringify(schemas[o]) === JSON.stringify(schemas[v])) ?? schemas[v]]));
  const text = JSON.stringify({ now: NOW, secret: SECRET, steps: STEPS, schemas: told, shape: final, cases: list }) + "\n";
  if (text.length > 400_000) throw new Error(`storage-steps.json would be ${text.length} bytes`);
  fs.writeFileSync(path.join(here, "storage-steps.json"), text);
  console.log(`storage-steps.json: ${list.length} cases, ${text.length} bytes`);
  for (const c of list) console.log(`  ${c.name}: changed ${Object.keys(c.after).join(", ") || "nothing"}; gone ${c.gone.join(", ") || "none"}; other tables ${Object.keys(c.shape).join(", ") || "none"}`);
}

const [mode, a, b] = process.argv.slice(2);
const work = async () => {
  if (mode === "schema") return schemaOf(a, b);
  if (mode === "start") { const { c, sql } = JSON.parse(fs.readFileSync(a, "utf8")); return start(c, sql, b); }
  return main();
};
work().then(() => process.exit(0), (e) => { console.error(e); process.exit(1); });
