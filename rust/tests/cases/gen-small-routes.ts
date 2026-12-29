// Writes rust/tests/cases/small-routes.json: the small reads and writes of rust/src/small_routes.rs as
// Node's own routes answer them (health, provider key, expiry, measured quality, subtitle accounts), one
// after another on a temp database with a set clock, the route gate in front; and what Node's nightly
// clean-up leaves of a database and of an image folder (rust/crates/upkeep/src/cleanup.rs).
//
// After each request: the answer, what a subtitle site was asked and said (a stand-in for all of them;
// nothing leaves this machine), the rows when they changed (what is encrypted, in the clear after
// `open:`), and whose `updatedAt` moved. `left`: Rust leaves it to Node, for this reason; not sent here.
// Keys and passwords are plain words; the server's secret and the front door's token are made anew by
// each run. Run: node scripts/in-temp.mjs rust/tests/cases/gen-small-routes.ts
import assert from "node:assert/strict";
import crypto from "node:crypto";
import fs from "node:fs";
import os from "node:os";
import path from "node:path";
import { createRequire } from "node:module";
import { fileURLToPath } from "node:url";

const here = path.dirname(fileURLToPath(import.meta.url));
const words = (n: number) => Array.from({ length: n }, () => ["amber", "birch", "cedar", "delta", "ember", "fjord", "grove", "heron"][crypto.randomInt(8)]).join(" ");
const SECRET = words(16);
const FRONT = crypto.randomBytes(32).toString("hex");
const DATA = fs.mkdtempSync(path.join(os.tmpdir(), "pc-gen-small-routes-"));
process.env.SQLITE_DB_PATH = DATA;
process.env.JWT_SECRET = SECRET;
process.env.PORTALCAST_FRONT_TOKEN = FRONT; // the door exists
process.env.RUST_LEAVE = "small"; // and the clean-up is Node's
process.env.LOG_LEVEL = "fatal";
for (const name of ["OPENSUBTITLES_API_KEY", "SUBDL_API_KEY", "PORTALCAST_CONTROL_SOCKET", "PORTALCAST_CONTROL_PORT", "TRUSTED_PROXIES"]) delete process.env[name];
// Should anything go out all the same, it ends here.
process.env.HTTP_PROXY = process.env.HTTPS_PROXY = "http://127.0.0.1:1";

const RealDate = Date;
const START = RealDate.UTC(2026, 11, 22, 10, 0, 0);
let clock = START;
class FakeDate extends RealDate {
  constructor(...args: any[]) { if (args.length === 0) super(clock); else super(...(args as [any])); }
  static now() { return clock; }
}
(globalThis as any).Date = FakeDate;

const text = (ms: number) => new RealDate(ms).toISOString().replace("T", " ").replace("Z", " +00:00");
const js = (o: unknown) => JSON.stringify(o);
const MIN = 60_000, HOUR = 60 * MIN, DAY = 24 * HOUR;
const BS = "\\";

type Said = { status: number; body: string };
interface Case {
  name: string; method: string; url: string;
  /** Whose token; `token`: an odd Authorization header instead; neither: signed out. */
  user?: number; token?: string;
  body?: string; type?: string;
  active?: number; gone?: number;
  provider?: Record<string, unknown>;
  serverKeys?: { openSubtitlesKey?: string; subdlKey?: string };
  portal?: "answers" | "is gone";
  expiry?: () => unknown;
  says?: Said;
  left?: string;
}

const OWN = "own-key-".repeat(3), OTHER = "other-key-".repeat(2), KEPT = "kept-key-".repeat(2), SUB = "sub-key-".repeat(2), PASS = "pass word";
const USERS: { id: number; role?: string; active?: number | null; name?: string; pass?: string; key?: string; subdl?: string }[] = [
  { id: 1 }, { id: 2, name: "mara", pass: PASS, key: KEPT, subdl: SUB }, { id: 3, active: 0, key: KEPT }, { id: 4, role: "admin", name: "Zoë \"Z\"", pass: PASS },
  { id: 5, key: KEPT }, { id: 6, active: null }, { id: 7, subdl: SUB }, { id: 8 }, { id: 9 },
];
type Media = [profile: number, type: string, id: string, width: number, height: number, fps: number | null, codec: string | null];
const MEDIA: Media[] = [
  [2, "movie", "101", 1920, 1080, 23.976, "hevc"], [2, "movie", "102", 3840, 1600, 60, "h264"], [2, "movie", "103", 720, 576, null, null], [2, "episode", "101", 1280, 720, 25, "avc1.640028"],
  [2, "episode", "L55", 640, 360, 29.97, "h264 \"main\""], [2, "movie", String(2 ** 48 + 5), 2560, 1440, 50, "av1"], [1, "movie", "101", 640, 480, 25, "mpeg4"], [0, "movie", "7", 854, 480, 30, "h264"],
];

const M = "/api/v2/media-info", O = "/api/user/opensubtitles", D = "/api/user/subdl", H = "/api/v2/health/iptv", K = "/api/v2/provider-key", X = "/api/v2/expiry";
const get = (name: string, url: string, more: Partial<Case> = {}): Case => ({ name, method: "GET", url, user: 1, ...more });
const send = (method: string, url: string) => (name: string, body: unknown, more: Partial<Case> = {}): Case => ({ name, method, url, user: 1, body: typeof body === "string" ? body : js(body), ...more });
const report = send("POST", M), open = send("PUT", O), subdl = send("PUT", D);
const del = (name: string, url: string, more: Partial<Case> = {}): Case => ({ name, method: "DELETE", url, user: 1, ...more });
const film = (more: Record<string, unknown> = {}) => ({ itemType: "movie", itemId: "500", width: 1920, height: 1080, fps: 23.976, codec: "h264", ...more });

const GOOD: Said = { status: 200, body: js({ user: { allowed_downloads: 20 }, base_url: "api.opensubtitles.invalid", token: "yes", status: 200 }) };
const FORMATS: Said = { status: 200, body: js({ data: { output_formats: ["srt"] } }) };
const FOUND: Said = { status: 200, body: js({ status: true, results: [], subtitles: [] }) };
const NO: Said = { status: 401, body: js({ message: "invalid username/password", status: 401 }) };

const CASES: Case[] = [
  // Whoever the gate stops.
  ...([["GET", H], ["GET", K], ["GET", X], ["GET", `${M}?ids=movie:101`], ["GET", O]] as const).map(([method, url]) => ({ name: `signed out: ${url}`, method, url })),
  { name: "signed out: a report", method: "POST", url: M, body: js(film()) }, { name: "signed out: a key", method: "PUT", url: D, body: js({ apiKey: SUB }) }, { name: "signed out: removing", method: "DELETE", url: O },
  get("a token that is none", H, { user: undefined, token: "Bearer not.a.token" }), get("no Bearer", K, { user: undefined, token: "Basic abc" }),
  get("a disabled account", O, { user: 3 }), report("a disabled account reports", film(), { user: 3 }), del("a disabled account removes", O, { user: 3 }), get("isActive null", K, { user: 6 }), get("an account that never was", H, { user: 99 }),

  // Health and the provider's key.
  get("health: never looked at", H), get("health: with a query", `${H}?t=1`), get("health: the portal answers", H, { portal: "answers" }), get("health: an admin", H, { user: 4 }),
  get("health: the portal is gone", H, { portal: "is gone" }), get("health: later", H), get("health: back", H, { portal: "answers" }),
  get("key: Stalker", K, { provider: { providerType: "stalker", hostname: "portal.invalid", port: 8080 } }), get("key: without a port", K, { provider: { providerType: "stalker", hostname: "portal.invalid", port: undefined } }),
  get("key: Xtream", K, { provider: { providerType: "xtream", hostname: "portal.invalid", port: 80 }, user: 4 }), get("key: a playlist", K, { provider: { providerType: "m3u", hostname: "", m3uUrl: "http://list.invalid/a.m3u?x=1" } }),
  get("key: nothing set", K, { provider: { providerType: "", hostname: "", port: "", m3uUrl: "" } }),

  // Expiry.
  get("expiry: a date", X, { expiry: () => "December 31, 2027, 12:00 am" }), get("expiry: none", X, { expiry: () => null }), get("expiry: a text with quotes", X, { expiry: () => "\"2027\" / é" }), get("expiry: a number", X, { expiry: () => 1830297600 }),
  get("expiry: empty", X, { expiry: () => "" }), get("expiry: an admin", X, { user: 4, expiry: () => "2027-01-01" }),
  get("expiry: the portal fails", X, { expiry: () => { throw Object.assign(new Error("x"), { response: { status: 500 } }); } }), get("expiry: it breaks", X, { expiry: () => { throw new Error("x"); } }),
  get("expiry: it cannot be reached", X, { expiry: () => { throw Object.assign(new Error("connect"), { code: "ECONNREFUSED" }); } }),

  // Reading what was measured.
  get("ids: one", `${M}?ids=movie:101`), get("ids: encoded, both kinds", `${M}?ids=movie%3A101%2Cepisode%3A101`), get("ids: none", M), get("ids: empty", `${M}?ids=`), get("ids: unknown", `${M}?ids=movie:999,episode:102`),
  get("ids: spaces, zeros and prefixes", `${M}?ids=+movie:0101+,,movie:movie_102,%20episode:%20L55`), get("ids: twice the same", `${M}?ids=movie:101,movie:103,movie:101`), get("ids: other kinds", `${M}?ids=series:101,movie,movie:,:101,Movie:101`),
  get("ids: more parts", `${M}?ids=movie:101:9`), get("ids: given twice", `${M}?ids=movie:101&ids=movie:102`), get("ids: with other names", `${M}?v=1&ids=movie:102&IDS=movie:101`), get("ids: of a second provider", `${M}?ids=movie:${2 ** 48 + 5}`),
  get("ids: more than 200", `${M}?ids=${Array.from({ length: 199 }, (_, i) => `movie:${2000 + i}`).join(",")},movie:101,movie:102`), get("ids: odd characters", `${M}?ids=${encodeURIComponent("movie:\"é\",movie:101")}`),
  get("ids: an admin", `${M}?ids=movie:101`, { user: 4 }), get("ids: another profile", `${M}?ids=movie:101,movie:102`, { active: 1 }), get("ids: no active profile", `${M}?ids=movie:101,movie:7`, { active: 0 }), get("ids: back", `${M}?ids=movie:101`, { active: 2 }),
  get("ids: a number too long", `${M}?ids=movie:12345678901234567890`, { left: "odd_value" }), get("ids: a broken escape", `${M}?ids=movie%3`, { left: "shape" }),

  // Reports, as the web app and the TV send them.
  report("report: the web", film()), report("report: the same again", film()), report("report: the TV", `{"itemType":"episode","itemId":"9001","width":3840,"height":2160,"fps":59.94005994005994,"codec":"hevc"}`), report("report: the TV, a whole rate", `{"itemType":"movie","itemId":"501","width":1280,"height":536,"fps":25.0}`),
  report("report: the TV, again", `{"itemType":"movie","itemId":"501","width":1280,"height":536,"fps":25.0}`), report("report: no rate, no codec", { itemType: "movie", itemId: "502", width: 720, height: 576 }), report("report: both null", film({ itemId: "502", fps: null, codec: null })), report("report: another viewer corrects it", film({ height: 800, fps: 24 }), { user: 2 }),
  report("report: an admin", film({ itemId: "503" }), { user: 4 }), report("report: a file of My Library", film({ itemId: "LF12" })), report("report: a prefix", film({ itemId: " movie_0504 " })), report("report: a number as id", film({ itemId: 505 })), report("report: id 0", film({ itemId: 0 })), report("report: id true", film({ itemId: true })),
  report("report: sizes as text", film({ itemId: "506", width: "1920", height: " 1080 ", fps: "50" })), report("report: a rate rounded", film({ itemId: "507", fps: 23.9760239 })), report("report: an empty codec", film({ itemId: "508", codec: "" })), report("report: the longest codec", film({ itemId: "509", codec: "é".repeat(40) })), report("report: more fields", { ...film({ itemId: "510" }), title: "x", profileId: 9 }),
  report("report: the smallest", film({ itemId: "511", width: 16, height: 16, fps: 1 })), report("report: the largest", film({ itemId: "512", width: 8192, height: 8192, fps: 240 })), report("report: another profile", film(), { active: 1 }), report("report: no active profile", film(), { active: 0 }), report("report: back", film(), { active: 2 }), report("report: a charset", film({ itemId: "513" }), { type: "application/json; charset=utf-8" }),
  report("report: of a second provider", film({ itemId: String(2 ** 48 + 77) })),
  report("bad report: no type", { itemId: "1", width: 1920, height: 1080 }), report("bad report: a channel", film({ itemType: "live" })), report("bad report: a type that is a list", film({ itemType: ["movie"] })), report("bad report: no id", film({ itemId: undefined })), report("bad report: id null", film({ itemId: null })), report("bad report: id of spaces", film({ itemId: "  " })), report("bad report: a long id", film({ itemId: "x".repeat(65) })),
  report("bad report: too small", film({ width: 15 })), report("bad report: too large", film({ height: 8193 })), report("bad report: half a line", film({ height: 1080.5 })), report("bad report: no width", film({ width: undefined })), report("bad report: width null", film({ width: null })), report("bad report: width true", film({ width: true })), report("bad report: width empty", film({ width: "" })),
  report("bad report: rate 0", film({ fps: 0 })), report("bad report: rate 241", film({ fps: 241 })), report("bad report: rate empty", film({ fps: "" })), report("bad report: rate false", film({ fps: false })), report("bad report: a long codec", film({ codec: "x".repeat(41) })), report("bad report: a codec that is a number", film({ codec: 264 })), report("bad report: nothing in it", {}),
  report("report: an id that is a list", film({ itemId: ["5"] }), { left: "odd_value" }), report("report: a width that is a word", film({ width: "0x780" }), { left: "odd_value" }), report("report: a number too long", film({ itemId: "1".repeat(20) }), { left: "odd_value" }), report("report: an exponent", `{"itemType":"movie","itemId":"1","width":1.92E3,"height":1080}`, { left: "shape" }),
  report("report: not JSON", `{"itemType":`, { left: "shape" }), report("report: null", "null", { left: "shape" }), report("report: a list", "[1]", { left: "shape" }), report("report: too long", film({ note: "x".repeat(2100) }), { left: "shape" }), report("report: a form", "itemType=movie", { type: "application/x-www-form-urlencoded", left: "shape" }), report("report: a key twice", `{"itemType":"movie","itemType":"episode","itemId":"1","width":1920,"height":1080}`, { left: "shape" }),
  report("report: __proto__", `{"__proto__":{"a":1},"itemType":"movie"}`, { left: "shape" }), report("report: an escape", `{"itemType":"${BS}u006dovie","itemId":"1","width":1920,"height":1080}`, { left: "shape" }),

  // Subtitle accounts: how they stand.
  get("accounts: nothing", O), get("accounts: all of it", O, { user: 2 }), get("accounts: an admin's", O, { user: 4 }), get("accounts: only a key", O, { user: 5 }), get("accounts: only SubDL", O, { user: 7 }),
  get("accounts: the server has both keys", O, { serverKeys: { openSubtitlesKey: OTHER, subdlKey: SUB } }), get("accounts: the server has one", O, { user: 2, serverKeys: { openSubtitlesKey: "" } }), get("accounts: the server has none", O, { serverKeys: { subdlKey: "" } }),

  // OpenSubtitles, as the web app and the TV send it.
  open("login: the server has no key", { username: "nils", password: PASS }), open("login: the key kept", { username: "nils", password: PASS }, { user: 5, says: GOOD }), open("login: again", { username: "nils", password: PASS }, { user: 5, says: GOOD }), open("login: with a key", { username: "ida", password: "å \"b\" / c", apiKey: ` ${OWN} ` }, { says: GOOD }), open("accounts: a login of an admin", { username: "ada", password: PASS, apiKey: OWN }, { user: 4, says: GOOD }), get("accounts: after it", O),
  open("login: wrong", { username: "nils", password: "no", apiKey: OWN }, { says: NO }), open("login: the site is ill", { username: "nils", password: PASS, apiKey: OWN }, { says: { status: 503, body: "<html>Error 503</html>" } }), open("login: no token", { username: "nils", password: PASS, apiKey: OWN }, { says: { status: 200, body: "{}" } }), open("login: an empty token", { username: "nils", password: PASS, apiKey: OWN }, { says: { status: 200, body: js({ token: "" }) } }), open("login: a page", { username: "nils", password: PASS, apiKey: OWN }, { says: { status: 200, body: "<html>" } }), open("login: too many", { username: "nils", password: PASS, apiKey: OWN }, { says: { status: 429, body: js({ message: "slow" }) } }),
  open("key: taken", { apiKey: OTHER }, { user: 8, says: FORMATS }), open("key: refused", { apiKey: OWN }, { user: 8, says: { status: 401, body: "{}" } }), open("key: forbidden", { apiKey: OWN }, { user: 8, says: { status: 403, body: js({ message: "You cannot consume this service" }) } }), open("key: the site is ill, kept all the same", { apiKey: OWN }, { user: 8, says: { status: 500, body: "x" } }), open("key: others empty", { username: "", password: null, apiKey: OWN }, { user: 8, says: FORMATS }),
  open("bad: only a name", { username: "nils" }), open("bad: only a password", { password: PASS }), open("bad: a name and an empty password", { username: "nils", password: "" }), open("bad: nothing", {}), open("bad: all empty", { username: "", password: "", apiKey: "" }), open("bad: a key of spaces", { apiKey: "   " }), open("bad: a short key", { apiKey: "k".repeat(15) }), open("bad: a long key", { apiKey: "k".repeat(129) }), open("bad: a short key comes first", { username: "nils", apiKey: "short" }), open("bad: a key that is a number", { apiKey: 1234567890123456 }),
  open("login: the server's key", { username: "nils", password: PASS }, { serverKeys: { openSubtitlesKey: OTHER }, user: 7, left: "server_key" }), open("login: no answer", { username: "nils", password: PASS, apiKey: OWN }, { left: "site" }), open("key: no answer", { apiKey: OWN }, { left: "site" }), open("key: odd characters", { apiKey: "é".repeat(20) }, { left: "shape" }), open("login: a name that is a number", { username: 5, password: PASS }, { left: "shape" }), open("login: null", "null", { left: "shape" }), open("login: not JSON", "{", { left: "shape" }),
  del("remove: all of it", O, { user: 2 }), del("remove: again", O, { user: 2 }), del("remove: nothing there", O, { user: 7 }), del("remove: only a key", O, { user: 8 }), get("accounts: after removing", O, { user: 2 }),

  // SubDL.
  subdl("SubDL: taken", { apiKey: `  ${SUB}` }, { says: FOUND }), subdl("SubDL: another", { apiKey: "new.sub_key~new-sub" }, { user: 7, says: FOUND }), subdl("SubDL: refused", { apiKey: SUB }, { says: { status: 403, body: "{}" } }), subdl("SubDL: refused in words", { apiKey: SUB }, { says: { status: 200, body: js({ status: false, error: "Invalid API KEY" }) } }), subdl("SubDL: another complaint", { apiKey: SUB }, { user: 8, says: { status: 200, body: js({ status: false, error: "can't find movie" }) } }), subdl("SubDL: a complaint without words", { apiKey: SUB }, { user: 8, says: { status: 500, body: js({ status: false }) } }), subdl("SubDL: words, but status true", { apiKey: SUB }, { user: 8, says: { status: 200, body: js({ status: true, error: "key" }) } }), subdl("SubDL: a page", { apiKey: SUB }, { user: 8, says: { status: 200, body: "<html>key</html>" } }),
  subdl("bad SubDL: none", {}), subdl("bad SubDL: null", { apiKey: null }), subdl("bad SubDL: short", { apiKey: " short " }), subdl("bad SubDL: long", { apiKey: "k".repeat(129) }), subdl("SubDL: no answer", { apiKey: SUB }, { left: "site" }), subdl("SubDL: a number", { apiKey: 1234567890 }, { left: "shape" }), subdl("SubDL: odd characters", { apiKey: "key&film=1" }, { left: "shape" }),
  del("SubDL: remove", D, { user: 7 }), del("SubDL: remove again", D, { user: 7 }), del("SubDL: remove, others stay", D),

  // An account deleted within the minute the gate keeps it.
  get("gone: before", O, { user: 9 }), get("gone: the accounts", O, { user: 9, gone: 9 }), open("gone: a login", { username: "nils", password: PASS, apiKey: OWN }, { user: 9 }), subdl("gone: SubDL", { apiKey: SUB }, { user: 9, says: FOUND }), del("gone: removing", O, { user: 9 }), del("gone: removing SubDL", D, { user: 9 }), report("gone: a report", film({ itemId: "514" }), { user: 9 }),
];

async function main() {
  const { default: axios, AxiosError } = await import("axios");
  let says: Said | null = null, probe: "answers" | "is gone" = "answers";
  const asked: Record<string, unknown>[] = [];
  const adapter = async (config: any) => {
    const url = axios.getUri(config);
    const answer = (said: Said) => {
      const response = { data: said.body, status: said.status, statusText: "", headers: {}, config, request: {} } as any;
      if (!config.validateStatus || config.validateStatus(said.status)) return response;
      throw new AxiosError(`Request failed with status code ${said.status}`, "ERR", config, {}, response);
    };
    if (url.includes("portal.invalid")) {
      if (probe === "is gone") throw new AxiosError("connect", "ECONNREFUSED", config);
      return answer({ status: 200, body: "" });
    }
    const headers = config.headers.toJSON();
    const told: Record<string, unknown> = { method: String(config.method).toUpperCase(), url };
    if (!url.startsWith("https://api.subdl.com")) for (const [k, v] of Object.entries(headers)) if (["api-key", "accept", "user-agent", "content-type", "authorization"].includes(k.toLowerCase())) told[k.toLowerCase()] = v;
    if (config.data !== undefined) told.body = config.data;
    asked.push(told);
    if (!says) throw new Error(`nobody answers ${url.split("?")[0]}`);
    return answer(says);
  };
  // The server's modules may load axios's other build.
  for (const client of [axios, createRequire(import.meta.url)("axios")]) (client.default ?? client).defaults.adapter = client.defaults.adapter = adapter;

  const { initDB, sequelize } = await import("../../../src/db");
  await initDB();
  const { loadSettings, saveSetting } = await import("../../../src/config/settings");
  await loadSettings();
  await saveSetting("catalogSnapshot", false);
  const { encryptSecret, decryptSecret } = await import("../../../src/auth/crypto");
  const run = (sql: string, replacements: unknown[] = []) => sequelize.query(sql, { replacements });
  const rows = async (sql: string) => (await sequelize.query(sql))[0] as Record<string, any>[];
  const AT = text(START - HOUR);
  const seal = (plain?: string) => (plain === undefined ? null : encryptSecret(plain));
  for (const [id, isActive] of [[1, 0], [2, 1]]) await run("INSERT INTO config_profiles (id, name, config, isActive, isEnabled, createdAt, updatedAt) VALUES (?, ?, '{}', ?, 1, ?, ?)", [id, `profile ${id}`, isActive, AT, AT]);
  for (const u of USERS) await run("INSERT INTO users (id, email, role, isActive, openSubtitlesUsername, openSubtitlesPasswordEnc, openSubtitlesApiKeyEnc, subdlApiKeyEnc, createdAt, updatedAt) VALUES (?, ?, ?, ?, ?, ?, ?, ?, ?, ?)",
    [u.id, `u${u.id}@example.invalid`, u.role ?? "user", u.active === undefined ? 1 : u.active, u.name ?? null, seal(u.pass), seal(u.key), seal(u.subdl), AT, AT]);
  for (const m of MEDIA) await run("INSERT INTO media_info (profileId, itemType, itemId, width, height, fps, codec, createdAt, updatedAt) VALUES (?, ?, ?, ?, ?, ?, ?, ?, ?)", [...m, AT, AT]);
  const SEALED = ["openSubtitlesPasswordEnc", "openSubtitlesApiKeyEnc", "subdlApiKeyEnc"];
  const opened = (list: Record<string, any>[]) => list.map((row) => Object.fromEntries(Object.entries(row).map(([k, v]) => [k, SEALED.includes(k) && v ? `open:${decryptSecret(v)}` : v])));
  const users = async (more = "") => opened(await rows(`SELECT id, ${more} openSubtitlesUsername, openSubtitlesPasswordEnc, openSubtitlesApiKeyEnc, subdlApiKeyEnc FROM users ORDER BY id`));
  const media = () => rows("SELECT profileId, itemType, itemId, width, height, fps, codec FROM media_info ORDER BY profileId, itemType, itemId");
  const stamps = async (table: string) => new Set((await rows(`SELECT id, updatedAt FROM ${table}`)).map((r) => `${r.id} ${r.updatedAt}`));
  const tables = {
    config_profiles: await rows("SELECT id, name, config, isActive, isEnabled FROM config_profiles"),
    users: await users("email, role, isActive, createdAt, updatedAt,"),
    media_info: await rows("SELECT profileId, itemType, itemId, width, height, fps, codec, createdAt, updatedAt FROM media_info"),
  };
  const first = { users: await users(), media: await media() };

  const Hapi = await import("@hapi/hapi");
  const { serverConfig, initialConfig } = await import("../../../src/config/server");
  const { serverManager } = await import("../../../src/serverManager");
  const { ConfigProfile } = await import("../../../src/models/ConfigProfile");
  const { registerRouteGate } = await import("../../../src/auth/routeGate");
  const { registerProviderDoor } = await import("../../../src/infra/providerDoor");
  const { registerHttpCaching } = await import("../../../src/infra/httpCaching");
  const { mediaInfoRoutes } = await import("../../../src/routes/streaming/mediaInfo");
  const { configRoutes } = await import("../../../src/routes/providerConfig");
  const { maintenanceRoutes } = await import("../../../src/routes/stalkerV2/maintenance") as any;
  const { userRoutes } = await import("../../../src/routes/account/user");
  const { startPortalHealth, iptvHealth } = await import("../../../src/services/portalHealth");
  const { serverSubtitleKeys } = await import("../../../src/content/subtitleKeys");
  const mediaInfo = await import("../../../src/content/mediaInfo");
  const { createJWT } = await import("../../../src/auth/jwt");
  let expiry: () => unknown = () => null;
  const provider = { getExpiry: async () => expiry() } as any;
  (serverManager as any).getProvider = () => provider;

  const server = Hapi.server({ routes: serverConfig.routes });
  registerRouteGate(server);
  registerHttpCaching(server);
  registerProviderDoor(server, () => provider, () => 0);
  server.route(mediaInfoRoutes);
  server.route(configRoutes.filter((r) => r.path === K));
  server.route(maintenanceRoutes.filter((r: any) => r.path === X));
  server.route(userRoutes);
  server.route({ method: "GET", path: H, handler: () => iptvHealth() }); // server.ts
  Object.assign(initialConfig, { providerType: "stalker", hostname: "portal.invalid", port: 80, https: false });

  const every = globalThis.setInterval;
  let look: (() => void) | null = null;
  /** Looks until the portal is what it should be: only after quiet minutes, so ten pass each time. */
  const portal = async (is: "answers" | "is gone") => {
    probe = is;
    const kept = { ...initialConfig };
    Object.assign(initialConfig, { providerType: "stalker", hostname: "portal.invalid", port: 80 });
    for (let i = 0; i < 3; i++) {
      clock += 10 * MIN;
      if (look) look();
      else {
        (globalThis as any).setInterval = (fn: any) => { look = fn; return every(() => undefined, 1e9).unref(); };
        startPortalHealth();
        globalThis.setInterval = every;
      }
      await new Promise((r) => setTimeout(r, 20));
    }
    Object.assign(initialConfig, kept);
    assert.equal(iptvHealth().iptv, is === "answers" ? "online" : "offline");
  };

  const out: string[] = [];
  let answered = 0, left = 0, stopped = 0;
  const last = { users: js(first.users), media: js(first.media) };
  for (const c of CASES) {
    clock += 1000;
    if (c.active !== undefined) for (const p of await ConfigProfile.findAll()) await p.update({ isActive: p.id === c.active });
    if (c.gone !== undefined) await run("DELETE FROM users WHERE id = ?", [c.gone]);
    if (c.provider) Object.assign(initialConfig, c.provider);
    if (c.portal) await portal(c.portal);
    for (const [key, value] of Object.entries(c.serverKeys ?? {})) await saveSetting(key, value);
    expiry = c.expiry ?? (() => { throw new Error("nobody asks this"); });
    says = c.says ?? null;
    asked.length = 0;

    const headers: Record<string, string> = {};
    if (c.token) headers.authorization = c.token;
    else if (c.user !== undefined) headers.authorization = `Bearer ${createJWT({ userId: c.user, role: USERS.find((u) => u.id === c.user)?.role ?? "user" }, 3600)}`;
    if (c.body !== undefined) headers["content-type"] = c.type ?? "application/json";
    const door = c.expiry ? (await server.inject({ method: "POST", url: "/__front/provider", payload: { op: "expiry", args: {} }, headers: { "x-portalcast-call": FRONT, authorization: headers.authorization } })).payload : undefined;
    const { iptv, ...health } = iptvHealth();
    const key = await server.inject({ url: K, headers: { authorization: `Bearer ${createJWT({ userId: 4, role: "admin" }, 3600)}` } });
    const { expiry: _e, says: _s, provider: _p, serverKeys: _k, portal: _o, left: why, ...about } = c;
    const known = { ...about, iptv, small: { provider: JSON.parse(key.payload).providerKey, ...health, ...serverSubtitleKeys() } };
    if (why) { left++; out.push(js({ ...known, left: why })); continue; }

    const before = { users: await stamps("users"), media: await stamps("media_info") };
    const res = await server.inject({ method: c.method as any, url: c.url, headers, payload: c.body });
    const now = { users: js(await users()), media: js(await media()) };
    const moved = async (table: string, was: Set<string>) => [...(await stamps(table))].filter((s) => !was.has(s)).map((s) => Number(s.split(" ")[0]));
    const isAccount = (c.url === O || c.url === D) && c.method !== "GET";
    const isStopped = [401, 403].includes(res.statusCode);
    if (isStopped) stopped++; else answered++;
    if (c.says) assert.equal(asked.length, 1, `${c.name}: the site was not asked`);
    if (res.statusCode === 500) assert.ok(c.expiry, `${c.name}: ${res.payload}`);
    out.push(js({
      ...known, status: res.statusCode, answer: res.payload, ...(door ? { door } : {}),
      ...(asked.length ? { site: { asked: [...asked], says: c.says } } : {}),
      ...(now.users !== last.users ? { users: JSON.parse(now.users) } : {}), ...(now.media !== last.media ? { media: JSON.parse(now.media) } : {}),
      movedUsers: await moved("users", before.users), movedMedia: (await moved("media_info", before.media)).length,
      ...(isAccount && res.statusCode === 200 ? { forgets: c.user } : {}),
    }));
    Object.assign(last, now);
  }

  // Node after the front door stored a report: what it holds is read again, and cards count as changed.
  let changes = 0;
  mediaInfo.onMediaInfoChange(() => { changes++; });
  await run("UPDATE media_info SET height = 2160 WHERE profileId = 2 AND itemType = 'movie' AND itemId = '101'");
  assert.equal(mediaInfo.getVideoInfo(2, "movie", "101")?.height, 1080);
  await mediaInfo.mediaInfoWrittenByFront();
  assert.deepEqual([mediaInfo.getVideoInfo(2, "movie", "101")?.height, changes > 0], [2160, true]);
  // The same message again changes nothing.
  changes = 0;
  await mediaInfo.mediaInfoWrittenByFront();
  assert.equal(changes, 0);
  // One it is left with is compared with the row, not with what it held before.
  await run("UPDATE media_info SET height = 720 WHERE profileId = 2 AND itemType = 'movie' AND itemId = '101'");
  await mediaInfo.recordMediaInfo(2, { itemType: "movie", itemId: "101", width: 1920, height: 2160, fps: 23.976, codec: "hevc" });
  assert.equal((await rows("SELECT height FROM media_info WHERE profileId = 2 AND itemType = 'movie' AND itemId = '101'"))[0].height, 2160);

  const cleanup = await cleaned(rows, run);
  const images = await trimmed(saveSetting);
  const head = js({ sealedWith: SECRET, tables, ...first, cleanup, images });
  fs.writeFileSync(path.join(here, "small-routes.json"), `${head.slice(0, -1)},"cases":[\n${out.join(",\n")}\n]}\n`);
  console.log(`${answered} answered, ${stopped} stopped by the gate, ${left} left to Node`);
}

/** What server.ts runDbCleanup and its page-cache job leave: the same deletes, by the same functions. */
async function cleaned(rows: (sql: string) => Promise<Record<string, any>[]>, run: (sql: string, values?: unknown[]) => Promise<unknown>) {
  const { Op } = await import("sequelize");
  const { EpgCache } = await import("../../../src/models/EpgCache");
  const { DeviceCode } = await import("../../../src/models/DeviceCode");
  const { ContentCache } = await import("../../../src/models/ContentCache");
  const { purgeRefreshTokens } = await import("../../../src/services/RefreshTokens");
  const { purgeStaleFailures } = await import("../../../src/services/StreamFailures");
  const now = clock;
  const at = (ago: number) => text(now - ago);
  for (const table of ["security_events", "refresh_tokens", "user_progress", "epg_cache"]) await run(`DELETE FROM ${table}`);
  for (const [i, ago] of [8 * DAY, 7 * DAY + 1000, 7 * DAY, 7 * DAY - 1000, HOUR].entries()) await run("INSERT INTO epg_cache (id, data, profileId, createdAt, updatedAt) VALUES (?, 'x', ?, ?, ?)", [i + 1, i, at(ago), at(ago)]);
  for (const [i, ago] of [30 * DAY, 1000, 0, -1000, -10 * MIN].entries()) await run("INSERT INTO device_codes (deviceCode, status, expiresAt, createdAt, updatedAt) VALUES (?, 'pending', ?, ?, ?)", [`code ${i}`, at(ago), at(ago + 10 * MIN), at(ago)]);
  await run("INSERT INTO device_codes (deviceCode, status, expiresAt, createdAt, updatedAt) VALUES ('no date', 'pending', NULL, ?, ?)", [at(0), at(0)]);
  const signIns: [string, number, number | null, number][] = [["ended long ago", 7 * DAY + 1000, null, 5 * DAY], ["ended a week ago", 7 * DAY, null, 5 * DAY], ["ended", 1000, null, 5 * DAY], ["ends now", 0, null, 4 * DAY], ["lives, yesterday", -29 * DAY, null, DAY], ["lives", -20 * DAY, null, 3 * DAY], ["lives, new", -30 * DAY, null, HOUR], ["revoked long ago", -20 * DAY, 7 * DAY + 1000, 9 * DAY], ["revoked a week ago", -20 * DAY, 7 * DAY, 9 * DAY], ["revoked lately", -20 * DAY, DAY, 2 * DAY], ["revoked and ended", DAY, DAY, 40 * DAY], ["revoked and ended long ago", 8 * DAY, 8 * DAY, 40 * DAY], ["rotated 59 days ago", -90 * DAY, 59 * DAY, 60 * DAY], ["rotated 61 days ago", -90 * DAY, 61 * DAY, 62 * DAY], ["rotated and ended long ago", 8 * DAY, 9 * DAY, 40 * DAY]];
  for (const [name, ends, revoked, made] of signIns) await run("INSERT INTO refresh_tokens (tokenHash, userId, family, revokedReason, expiresAt, revokedAt, createdAt, updatedAt) VALUES (?, 1, 'f', ?, ?, ?, ?, ?)", [name, name.startsWith("rotated") ? "rotated" : null, at(ends), revoked === null ? null : at(revoked), at(made), at(made)]);
  for (const [i, [ago, hidden]] of ([[31 * DAY, 0], [31 * DAY, 1], [30 * DAY, 0], [30 * DAY + 1, 0], [DAY, 0], [90 * DAY, null]] as const).entries()) await run("INSERT INTO stream_failures (id, profileId, itemType, itemId, autoHidden, createdAt, updatedAt) VALUES (?, 1, 'movie', ?, ?, ?, ?)", [i + 1, String(i), hidden, at(ago), at(ago)]);
  await run("DELETE FROM content_cache");
  for (let i = 0; i < 450; i++) await run("INSERT INTO content_cache (cacheKey, profileId, response, expiresAt, createdAt, updatedAt) VALUES (?, 1, '{}', ?, ?, ?)", [`page ${i}`, i === 449 ? null : at(i < 430 ? (i + 1) * 1000 : -(i - 430) * 1000), at(DAY), at(DAY)]);
  const of: Record<string, string> = { epg_cache: "id", device_codes: "deviceCode", refresh_tokens: "tokenHash", stream_failures: "id", content_cache: "cacheKey" };
  const tables = Object.fromEntries(await Promise.all(Object.keys(of).map(async (t) => [t, await rows(`SELECT * FROM ${t}`)])));

  const cutoff = new Date(Date.now() - 7 * 24 * 60 * 60 * 1000);
  await EpgCache.destroy({ where: { updatedAt: { [Op.lt]: cutoff } } });
  await DeviceCode.destroy({ where: { expiresAt: { [Op.lt]: new Date() } } });
  await purgeRefreshTokens();
  await purgeStaleFailures();
  await ContentCache.destroy({ where: { expiresAt: { [Op.lt]: new Date() } } });
  const left = Object.fromEntries(await Promise.all(Object.entries(of).map(async ([t, key]) => [t, { key, rows: (await rows(`SELECT CAST(${key} AS TEXT) AS k FROM ${t} ORDER BY 1`)).map((r) => r.k) }])));
  for (const [t, { rows: kept }] of Object.entries(left) as [string, { rows: string[] }][]) assert.ok(kept.length > 0 && kept.length < tables[t].length, `${t}: ${kept.length}`);
  return { now, tables, left };
}

/** Folders before and after evictImageCache: [file, bytes, minutes since it was used]. */
async function trimmed(saveSetting: (key: string, value: unknown) => Promise<unknown>) {
  const { evictImageCache, frontCleansUp } = await import("../../../src/content/imageCache");
  assert.equal(frontCleansUp, false);
  const relay = (n: number) => { const hash = crypto.createHash("sha1").update(`picture ${n}`).digest("hex"); return `relay/${hash.slice(0, 2)}/${hash}`; };
  const plans: { gb: number; files: [string, number, number][] }[] = [
    { gb: 1, files: [["w500/kqjL17yufvn9OVLyXYpvtyrFfak.jpg", 3000, 5], ["w1280/8Gxv8gSFCU0XGDykEGv7zR1n2ua.jpg", 4000, 9], [relay(1), 100, 1]] },
    { gb: 1, files: [["w185/kqjL17yufvn9OVLyXYpvtyrFfak.jpg", 10, 5], ["original/8Gxv8gSFCU0XGDykEGv7zR1n2ua.png", 10, 5], ["w500/kqjL17yufvn9OVLyXYpvtyrFfak.jpg", 10, 5], ["h632/qNBAXBIQlnOThrVvA6mA2B5ggV6.webp", 10, 1]] },
    { gb: 10_000 / 1024 ** 3, files: [["w500/kqjL17yufvn9OVLyXYpvtyrFfak.jpg", 3000, 50], ["w500/8Gxv8gSFCU0XGDykEGv7zR1n2ua.jpg", 3000, 10], ["w1280/qNBAXBIQlnOThrVvA6mA2B5ggV6.jpg", 3000, 40], [relay(2), 2000, 60], [relay(3), 2000, 5], ["w342/kqjL17yufvn9OVLyXYpvtyrFfak.jpg", 9000, 1], ["w500/rCzpDGLbOoPwLjy3OAm5NUPOTrC.jpg.12.1797933600250.part", 900, 30]] },
    { gb: 1000 / 1024 ** 3, files: [["original/IMG_2041.jpg", 3000, 50], ["w500/d41d8cd98f00b204e9800998ecf8427e.jpg", 3000, 50], ["w500/holiday.jpg", 3000, 50], ["2019/8Gxv8gSFCU0XGDykEGv7zR1n2ua.jpg", 3000, 50], ["w500/8Gxv8gSFCU0XGDykEGv7zR1n2ua.jpg", 1500, 10], ["original/8Gxv8gSFCU0XGDykEGv7zR1n2ua.jpg", 800, 10]] },
    { gb: 1, files: [["original/IMG_2041.jpg", 3000, 50]] },
    { gb: 1000 / 1024 ** 3, files: [["w500/kqjL17yufvn9OVLyXYpvtyrFfak.jpg", 3000, 50], [relay(4), 800, 10]] },
  ];
  const done = [];
  for (const [n, { gb, files }] of plans.entries()) {
    const folder = path.join(DATA, `images ${n}`);
    for (const [name, size, age] of files) {
      const file = path.join(folder, name);
      fs.mkdirSync(path.dirname(file), { recursive: true });
      fs.writeFileSync(file, Buffer.alloc(size));
      const used = new RealDate(START - age * MIN);
      fs.utimesSync(file, used, used);
    }
    await saveSetting("imageCacheFolder", folder);
    await saveSetting("imageCacheGb", gb);
    const summary = await evictImageCache();
    done.push({ gb, files, summary, left: files.map(([name]) => name).filter((name) => fs.existsSync(path.join(folder, name))) });
  }
  return done;
}

main().then(() => process.exit(0), (e) => { console.error(e); process.exit(1); });
