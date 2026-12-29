// Writes rust/tests/cases/admin-profiles.json: what Admin › IPTV (src/routes/account/profiles.ts, providerConfig.ts
// and admin/titleWords.ts: profiles, the active one's configuration, clear cache, word lists) answers and stores in
// each situation. Per case: the tables before, the request, who asks, Node's answer and the tables after it.
// rust/crates/admin/src/admin_profiles.rs, profile_secrets.rs and title_words.rs must do the same. Where they do otherwise on
// purpose, `differs` says why, `answer` is what Rust must give, and nothing is changed unless `after` is there.
// Node's answers hold the MAC and `tokens`; the test covers them before it compares, for Rust sends neither.
//
// Configs are recorded as they are when opened, never sealed. Nothing leaves this process: the network is shut before
// anything of src/ is loaded. Invented accounts at *.invalid only.
// Run: node scripts/in-temp.mjs rust/tests/cases/gen-admin-profiles.ts
import "./provider-stand-in"; // first: from here on no connection leaves this machine
import axios from "axios"; // the instance src/ uses
import fs from "fs";
import http from "http";
import https from "https";
import os from "os";
import path from "path";

const shut = (what: string) => (..._args: any[]) => { throw new Error(`a generator tried to reach the network (${what})`); };
for (const m of [http, https] as any[]) for (const f of ["request", "get"]) m[f] = shut(f);
(globalThis as any).fetch = shut("fetch");
for (const m of ["get", "post", "put", "patch", "delete", "head", "options", "request"]) (axios as any)[m] = shut(`axios.${m}`);

const folder = fs.mkdtempSync(path.join(process.env.PC_GEN_FOLDER ?? os.tmpdir(), "pc-gen-admin-profiles-"));
for (const k of Object.keys(process.env)) if (/^(ADMIN|SMTP|FRONT|RUST|PORTALCAST|STALKER)_/.test(k)) delete process.env[k];
process.env.JWT_SECRET = "test-secret-for-the-parity-cases-only-0123456789";
process.env.SQLITE_DB_PATH = folder;
const here = path.dirname(new URL(import.meta.url).pathname.replace(/^\/([A-Za-z]:)/, "$1"));

// Time stands still, so that rows and answers have times that can be compared.
const RealDate = Date;
const NOW = RealDate.UTC(2026, 11, 22, 10, 0, 0, 250);
class StoodDate extends RealDate {
  constructor(...args: any[]) { if (args.length) super(...(args as [any])); else super(NOW); }
  static now() { return NOW; }
}
globalThis.Date = StoodDate as DateConstructor;
const stamp = (ms: number) => new RealDate(ms).toISOString().replace("T", " ").replace("Z", " +00:00");
const at = (hour: number) => stamp(RealDate.UTC(2026, 10, 1, hour, 0, 0, 0));

type Row = Record<string, any>;
type Tables = { config_profiles: Row[]; system_config: Row[]; kept: Record<string, number[]> };

const HIDDEN = "********";
const PORTAL = {
  hostname: "portal-one.invalid", port: 8080, https: false, contextPath: "stalker_portal", mac: "00:1A:79:0A:0B:4F", deviceId1: "D1", deviceId2: "", serialNumber: "S1", stbType: "MAG254",
  groups: ["News"], proxy: false, tokens: [], playCensored: false, providerType: "stalker", username: "one", password: "word-one",
};
const XTREAM = { hostname: "xtream-two.invalid", port: "80", contextPath: "", mac: "", stbType: "", groups: [], proxy: false, tokens: [], playCensored: true, providerType: "xtream", username: "two", password: "word two&" };
const LISTED = {
  hostname: "", port: "", contextPath: "", mac: "00:1A:79:0A:0B:4F", stbType: "", groups: [], proxy: false, tokens: [], playCensored: false, providerType: "m3u", username: "", password: "",
  m3uUrl: "http://list-three.invalid/get.php?username=three&password=word-three&type=m3u_plus", xmltvUrl: "http://three:word-three@list-three.invalid/guide/three/word-three/a.xml?x=1#top",
};
const row = (id: number, config: unknown, more: Row = {}): Row => ({ id, name: `P${id}`, description: null, config, isActive: 0, isEnabled: 1, createdAt: at(id), updatedAt: at(id), ...more });
interface World { profiles: Row[]; slots?: unknown; words?: Record<number, unknown> }
const BASE: World = { profiles: [row(1, PORTAL, { isActive: 1, description: "the first" }), row(2, XTREAM), row(3, LISTED), row(4, { ...PORTAL, hostname: "portal-four.invalid", mac: "00:1A:79:0A:0C:11", password: "word-four" }, { isEnabled: 0 })], slots: { 1: 0 } };
const masked = (config: Row): Row => ({ ...config, ...(config.password ? { password: HIDDEN } : {}) });
const MASKED_LIST = {
  ...LISTED, m3uUrl: `http://list-three.invalid/get.php?username=three&password=${HIDDEN}&type=m3u_plus`,
  xmltvUrl: `http://three:${HIDDEN}@list-three.invalid/guide/three/${HIDDEN}/a.xml?x=1#top`,
};
const EDITS = {
  languages: { add: [{ spelling: " Klingon  Dub ", language: "klingon" }, { spelling: "KL", language: "Klingon" }], remove: ["Hin", "hin"] },
  tags: { add: ["Rip&Burn", "o'clock"], remove: ["4K"] }, channels: { add: ["My  Channel", "my channel", "Žluť TV"], remove: ["hum tv"] },
};

interface Case { name: string; ask: string; body?: unknown; who?: "admin" | "viewer"; world?: World; differs?: { why: string; status: number; error?: string; json?: unknown; after?: (b: Tables, n: Tables) => Tables } }
const bad = (why: string, error: string, status = 400) => ({ why, status, error });
const full = (n: number) => Object.fromEntries(Array.from({ length: n }, (_, i) => [i + 1, i]));
const CASES: Case[] = [
  // ---- looking ----
  { name: "all profiles", ask: "GET /profiles" },
  { name: "all profiles, none", ask: "GET /profiles", world: { profiles: [] } },
  { name: "all profiles, by a viewer", ask: "GET /profiles", who: "viewer" },
  ...[1, 2, 3, 4, 9].map((id) => ({ name: `profile ${id}`, ask: `GET /profiles/${id}` })),
  { name: "a number with more behind it", ask: "GET /profiles/2abc" },
  { name: "the configuration", ask: "GET /config" },
  { name: "the configuration, by a viewer", ask: "GET /config", who: "viewer" },
  { name: "the configuration, a playlist", ask: "GET /config", world: { profiles: [row(3, LISTED, { isActive: 1 })], slots: { 3: 0 } } },

  // ---- a new one ----
  { name: "create", ask: "POST /profiles", body: { name: "  New one ", description: "d", config: { ...XTREAM, hostname: "new.invalid", password: "typed" } } },
  { name: "create, switched off", ask: "POST /profiles", body: { name: "New", config: XTREAM, isEnabled: false } },
  { name: "create, no name", ask: "POST /profiles", body: { name: "  ", config: XTREAM } },
  { name: "create, no config", ask: "POST /profiles", body: { name: "New" } },
  { name: "create, a name there is", ask: "POST /profiles", body: { name: "P2", config: XTREAM } },
  { name: "create, by a viewer", ask: "POST /profiles", body: { name: "New", config: XTREAM }, who: "viewer" },
  { name: "copy the portal", ask: "POST /profiles", body: { name: "Copy", config: masked(PORTAL) } },
  { name: "copy an account", ask: "POST /profiles", body: { name: "Copy", config: masked(XTREAM) } },
  { name: "copy a playlist", ask: "POST /profiles", body: { name: "Copy", config: MASKED_LIST } },
  { name: "copy, seeded from the active one", ask: "POST /profiles", body: { name: "Copy", config: { ...masked(PORTAL), hostname: "other.invalid" } } },
  { name: "copy an account to another address", ask: "POST /profiles", body: { name: "Copy", config: { ...masked(XTREAM), hostname: "other.invalid" } }, world: { profiles: [row(2, XTREAM, { isActive: 1 })], slots: { 2: 0 } } },
  { name: "copy a link nobody has the password of", ask: "POST /profiles", body: { name: "Copy", config: { ...MASKED_LIST, m3uUrl: `http://else.invalid/get.php?password=${HIDDEN}`, xmltvUrl: "" } } },
  { name: "create, a password that is hidden and nobody has", ask: "POST /profiles", body: { name: "New", config: { ...XTREAM, password: HIDDEN } }, world: { profiles: [] }, differs: bad("Node saves it without a password", "The password is hidden here and not stored under this profile: type it in.") },
  { name: "create, a name that is no text", ask: "POST /profiles", body: { name: 5, config: XTREAM }, differs: bad("Node fails (500)", "Name must be text") },
  { name: "create, a config that is no object", ask: "POST /profiles", body: { name: "New", config: "x" }, differs: bad("Node stores the text", "Config must be an object") },
  { name: "create, half a MAC", ask: "POST /profiles", body: { name: "New", config: { ...PORTAL, mac: "00:1A:79" } }, differs: bad("Node stores any text", "The MAC address must look like 00:1A:79:12:34:56") },

  // ---- a changed one ----
  { name: "rename", ask: "PUT /profiles/2", body: { name: " Two ", description: "second" } },
  { name: "rename the active one", ask: "PUT /profiles/1", body: { name: "One" } },
  { name: "rename to what it is", ask: "PUT /profiles/2", body: { name: "P2" } },
  { name: "rename to a name there is", ask: "PUT /profiles/2", body: { name: "P1" } },
  { name: "rename to nothing", ask: "PUT /profiles/2", body: { name: "   " }, differs: bad("Node stores an empty name", "Name must not be empty") },
  { name: "change one there is not", ask: "PUT /profiles/9", body: { name: "x" } },
  { name: "change, by a viewer", ask: "PUT /profiles/2", body: { name: "x" }, who: "viewer" },
  { name: "change an account, its password hidden", ask: "PUT /profiles/2", body: { config: { ...masked(XTREAM), contextPath: "c" } } },
  { name: "change an account's address, its password hidden", ask: "PUT /profiles/2", body: { config: { ...masked(XTREAM), port: 8000 } } },
  { name: "change an account to https, its password hidden", ask: "PUT /profiles/2", body: { config: { ...masked(XTREAM), https: true, port: "443" } } },
  { name: "change a playlist's server, its password hidden", ask: "PUT /profiles/3", body: { config: { ...MASKED_LIST, m3uUrl: MASKED_LIST.m3uUrl.replace("list-three", "elsewhere") } } },
  { name: "change an account, a new password", ask: "PUT /profiles/2", body: { config: { ...XTREAM, password: "typed" } } },
  { name: "change the active portal", ask: "PUT /profiles/1", body: { config: { ...masked(PORTAL), hostname: "moved.invalid" } } },
  { name: "change a playlist, all hidden", ask: "PUT /profiles/3", body: { config: { ...MASKED_LIST, m3uUrl: MASKED_LIST.m3uUrl.replace("m3u_plus", "m3u") } } },
  { name: "change a playlist, a hidden link in the other field", ask: "PUT /profiles/3", body: { config: { ...MASKED_LIST, m3uUrl: MASKED_LIST.xmltvUrl, xmltvUrl: MASKED_LIST.m3uUrl } } },
  { name: "change a playlist, a hidden part of the path", ask: "PUT /profiles/3", body: { config: { ...MASKED_LIST, m3uUrl: `http://list-three.invalid/get/three/${HIDDEN}/list.m3u` } } },
  { name: "change a playlist, a hidden link where none is stored", ask: "PUT /profiles/2", body: { config: { ...masked(XTREAM), m3uUrl: MASKED_LIST.m3uUrl } } },
  { name: "switch the active one off by a change", ask: "PUT /profiles/1", body: { isEnabled: false }, differs: bad("Node switches it off and goes on with it", "Cannot disable active profile. Switch to another profile first.") },
  { name: "switch one off by a change", ask: "PUT /profiles/2", body: { isEnabled: false } },

  // ---- gone ----
  { name: "delete", ask: "DELETE /profiles/2", world: { ...BASE, words: { 1: EDITS } } },
  { name: "delete the active one", ask: "DELETE /profiles/1" },
  { name: "delete one there is not", ask: "DELETE /profiles/9" },
  { name: "delete, by a viewer", ask: "DELETE /profiles/2", who: "viewer" },

  // ---- on and off ----
  { name: "enable", ask: "POST /profiles/4/enable" },
  { name: "enable one there is not", ask: "POST /profiles/9/enable" },
  { name: "disable", ask: "POST /profiles/2/disable" },
  { name: "disable the active one", ask: "POST /profiles/1/disable" },

  // ---- another active one ----
  { name: "activate, its first time", ask: "POST /profiles/2/activate" },
  { name: "activate, it has its range", ask: "POST /profiles/2/activate", world: { ...BASE, slots: { 1: 0, 2: 3 } } },
  { name: "activate the active one", ask: "POST /profiles/1/activate" },
  { name: "activate, nobody has a range", ask: "POST /profiles/2/activate", world: { ...BASE, slots: undefined } },
  { name: "activate, none is active", ask: "POST /profiles/3/activate", world: { profiles: BASE.profiles.map((p) => ({ ...p, isActive: 0 })), slots: { 1: 0, 7: 5 } } },
  { name: "activate, one that is off", ask: "POST /profiles/4/activate" },
  { name: "activate, there is none", ask: "POST /profiles/9/activate" },
  { name: "activate, by a viewer", ask: "POST /profiles/2/activate", who: "viewer" },
  { name: "activate, the last range", ask: "POST /profiles/3/activate", world: { ...BASE, slots: { ...full(1), ...Object.fromEntries(Array.from({ length: 30 }, (_, i) => [i + 100, i + 1])) } } },
  { name: "activate, all ranges are used", ask: "POST /profiles/3/activate", world: { ...BASE, slots: { ...full(1), ...Object.fromEntries(Array.from({ length: 31 }, (_, i) => [i + 100, i + 1])) } } },

  // ---- the active one's configuration ----
  { name: "save the configuration, part of it", ask: "POST /config", body: { hostname: "moved.invalid", password: HIDDEN } },
  { name: "save the configuration, a few fields", ask: "POST /config", body: { playCensored: true, password: HIDDEN } },
  { name: "save the configuration, all of it", ask: "POST /config", body: { ...masked(PORTAL), port: "81", groups: ["News", "Sports"] } },
  { name: "save the configuration, by a viewer", ask: "POST /config", body: { hostname: "x" }, who: "viewer" },
  { name: "save the configuration, a hidden link", ask: "POST /config", body: { m3uUrl: MASKED_LIST.m3uUrl } },
  { name: "save the configuration, none is active", ask: "POST /config", body: { hostname: "x.invalid" }, world: { profiles: [row(2, XTREAM)] } },
  { name: "clear the cache", ask: "POST /clear-cache" },
  { name: "clear the cache, by a viewer", ask: "POST /clear-cache", who: "viewer" },
  { name: "clear the cache, none is active", ask: "POST /clear-cache", world: { profiles: [row(2, XTREAM)] } },

  // ---- word lists ----
  { name: "words", ask: "GET /admin/title-words/1" },
  { name: "words, with changes", ask: "GET /admin/title-words/2", world: { ...BASE, words: { 2: EDITS } } },
  { name: "words, stored ones that do not check out", ask: "GET /admin/title-words/2", world: { ...BASE, words: { 2: { tags: { add: ["(x"] } } } } },
  { name: "words, of nobody", ask: "GET /admin/title-words/9" },
  { name: "words, no number", ask: "GET /admin/title-words/2x" },
  { name: "words, by a viewer", ask: "GET /admin/title-words/1", who: "viewer" },
  { name: "save words", ask: "PUT /admin/title-words/2", body: EDITS },
  { name: "save words of the active one", ask: "PUT /admin/title-words/1", body: EDITS },
  { name: "save no words", ask: "PUT /admin/title-words/2", body: {}, world: { ...BASE, words: { 2: EDITS } } },
  { name: "save words, nulls", ask: "PUT /admin/title-words/2", body: { languages: null, tags: { add: null }, channels: 5 } },
  { name: "save words, no list", ask: "PUT /admin/title-words/2", body: { tags: { add: "hd" } } },
  { name: "save words, too many", ask: "PUT /admin/title-words/2", body: { tags: { remove: Array.from({ length: 301 }, () => "a") } } },
  { name: "save words, too many languages", ask: "PUT /admin/title-words/2", body: { languages: { add: Array.from({ length: 301 }, () => 1) } } },
  { name: "save words, a pattern", ask: "PUT /admin/title-words/2", body: { channels: { add: ["ok", "a|b"] } } },
  { name: "save words, a long one", ask: "PUT /admin/title-words/2", body: { tags: { add: ["x".repeat(61)] } } },
  { name: "save words, an empty one", ask: "PUT /admin/title-words/2", body: { tags: { add: [null] } } },
  { name: "save words, a number", ask: "PUT /admin/title-words/2", body: { tags: { add: [1080, true, ["a"]] } } },
  { name: "save words, a language without a spelling", ask: "PUT /admin/title-words/2", body: { languages: { add: [{ language: "x" }] } } },
  { name: "save words, a spelling without a language", ask: "PUT /admin/title-words/2", body: { languages: { add: [{ spelling: "x" }] } } },
];

async function main() {
  const { initDB, sequelize } = await import("../../../src/db");
  const { createJWT } = await import("../../../src/auth/jwt");
  const { encryptConfig, decryptConfig } = await import("../../../src/config/providerSecrets");
  const { initialConfig, loadActiveProfileFromDB } = await import("../../../src/config/server");
  const { defaultTitleWords } = await import("../../../src/content/titleClean");
  await initDB();
  const Hapi = await import("@hapi/hapi");
  const { profileRoutes } = await import("../../../src/routes/account/profiles");
  const { configRoutes } = await import("../../../src/routes/providerConfig");
  const { titleWordsRoutes } = await import("../../../src/routes/admin/titleWords");
  const server = Hapi.server();
  server.route([...profileRoutes, ...configRoutes.filter((r) => ["/api/config", "/api/clear-cache"].includes(r.path)), ...titleWordsRoutes]);
  const tokens = {
    admin: createJWT({ userId: 1, email: "person1@example.org", role: "admin" } as any),
    viewer: createJWT({ userId: 2, email: "person2@example.org", role: "user" } as any),
  };
  const defaults = { ...initialConfig };
  const run = (sql: string, replacements: unknown[] = []) => sequelize.query(sql, { replacements });
  const all = async (sql: string) => (await sequelize.query(sql, { type: "SELECT" as any })) as Row[];
  const parsed = (value: any) => (typeof value === "string" ? JSON.parse(value) : value);
  const LISTS = ["channels", "genres", "epg_cache", "content_cache", "user_progress"];
  const tables = async (): Promise<Tables> => {
    const kept: Record<string, number[]> = {};
    for (const t of LISTS) kept[t] = (await all(`SELECT DISTINCT profileId FROM ${t} ORDER BY profileId`)).map((r) => r.profileId);
    return {
      config_profiles: (await all("SELECT * FROM config_profiles ORDER BY id")).map((r) => ({ ...r, config: decryptConfig(parsed(r.config)) })),
      system_config: (await all("SELECT key, value FROM system_config WHERE key = 'profile_id_slots' OR key LIKE 'title_words_%' OR key LIKE 'epg_empty_%' ORDER BY key")).map((r) => ({ key: r.key, value: parsed(r.value) })),
      kept,
    };
  };
  // Every stored credential is sealed, or the case says nothing about it.
  const sealed = async () => { for (const r of await all("SELECT config FROM config_profiles")) for (const f of ["password", "username", "mac", "m3uUrl"]) { const v = parsed(r.config)[f]; if (typeof v === "string" && v && !v.startsWith("enc:")) throw new Error(`${f} is stored open`); } };

  const out: any[] = [];
  for (const c of CASES) {
    const world = c.world ?? BASE;
    for (const t of ["config_profiles", "system_config", "sqlite_sequence", ...LISTS]) await run(`DELETE FROM ${t}`);
    for (const p of world.profiles) {
      await run("INSERT INTO config_profiles (id, name, description, config, isActive, isEnabled, createdAt, updatedAt) VALUES (?, ?, ?, ?, ?, ?, ?, ?)", [p.id, p.name, p.description, JSON.stringify(encryptConfig(p.config)), p.isActive, p.isEnabled, p.createdAt, p.updatedAt]);
    }
    for (const id of [1, 2, 3, 4]) {
      await run("INSERT INTO channels (id, profileId, createdAt, updatedAt) VALUES (?, ?, ?, ?)", [`c${id}`, id, at(1), at(1)]);
      await run("INSERT INTO genres (id, profileId, createdAt, updatedAt) VALUES (?, ?, ?, ?)", [`g${id}`, id, at(1), at(1)]);
      await run("INSERT INTO epg_cache (profileId, createdAt, updatedAt) VALUES (?, ?, ?)", [id, at(1), at(1)]);
      await run("INSERT INTO content_cache (cacheKey, profileId, createdAt, updatedAt) VALUES (?, ?, ?, ?)", [`k${id}`, id, at(1), at(1)]);
      await run("INSERT INTO user_progress (userId, profileId, mediaId, createdAt, updatedAt) VALUES (1, ?, 'm', ?, ?)", [id, at(1), at(1)]);
      await run("INSERT INTO system_config (key, value, createdAt, updatedAt) VALUES (?, '{}', ?, ?)", [`epg_empty_${id}`, at(1), at(1)]);
    }
    const put = (key: string, value: unknown) => run("INSERT INTO system_config (key, value, createdAt, updatedAt) VALUES (?, ?, ?, ?)", [key, JSON.stringify(value), at(1), at(1)]);
    for (const [id, words] of Object.entries(world.words ?? {})) await put(`title_words_${id}`, words);
    if (world.slots) await put("profile_id_slots", world.slots);
    for (const k of Object.keys(initialConfig)) delete (initialConfig as any)[k];
    Object.assign(initialConfig, defaults);
    // The range is the case's own business: what loading gives is taken back.
    const before = await tables();
    await loadActiveProfileFromDB();
    if (!world.slots) await run("DELETE FROM system_config WHERE key = 'profile_id_slots'");
    if (JSON.stringify(await tables()) !== JSON.stringify(before)) throw new Error(`${c.name}: loading changed the tables`);

    const [method, url] = c.ask.split(" ");
    const who = c.who ?? "admin";
    const res = await server.inject({
      method, url: `/api${url}`, headers: { authorization: `Bearer ${tokens[who]}`, "content-type": "application/json" },
      ...(c.body === undefined ? {} : { payload: JSON.stringify(c.body) }),
    });
    await sealed();
    const node = await tables();
    const entry: any = { name: c.name, method, path: `/api${url}`, who, ...(c.body === undefined ? {} : { body: c.body }), before, status: res.statusCode, json: JSON.parse(res.payload), after: node };
    if (c.differs) {
      const { why, status, error, json, after } = c.differs;
      Object.assign(entry, { differs: why, node: { status: res.statusCode, json: entry.json }, status, json: json ?? { error }, after: after ? after(before, node) : before });
      if (entry.node.status === status && JSON.stringify(entry.node.json) === JSON.stringify(entry.json)) throw new Error(`${c.name}: no difference any more`);
    } else if (res.statusCode >= 500) throw new Error(`${c.name}: ${res.payload}`);
    if (entry.json?.defaults) {
      if (JSON.stringify(entry.json.defaults) !== JSON.stringify(defaultTitleWords())) throw new Error("other defaults");
      entry.json.defaults = "<defaults>";
    }
    if (JSON.stringify(entry.after) === JSON.stringify(before)) delete entry.after;
    if (!c.world) delete entry.before;
    out.push(entry);
    if (c.name === "all profiles") (out as any).base = before;
  }

  const text = `{"now":${NOW},"base":${JSON.stringify((out as any).base)},"defaults":${JSON.stringify(defaults)},"words":${JSON.stringify(defaultTitleWords())},"cases":[\n${out.map((c) => JSON.stringify(c)).join(",\n")}\n]}\n`;
  if (text.length > 380_000) throw new Error(`${text.length} bytes: too large`);
  fs.writeFileSync(path.join(here, "admin-profiles.json"), text);
  console.log(`${out.length} cases, ${out.filter((c) => c.differs).length} of them otherwise on purpose, ${text.length} bytes`);
  await sequelize.close();
}

main().then(() => { fs.rmSync(folder, { recursive: true, force: true }); process.exit(0); }, (e) => { console.error(e); process.exit(1); });
