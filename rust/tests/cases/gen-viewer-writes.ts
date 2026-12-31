// Writes rust/tests/cases/viewer-writes.json: a viewer's writes through Node's own routes
// (routes/account/user.ts: progress, watched, hidden, preferences, clear-history), one after
// another on a temp database with a set clock. After each: the answer, the viewer's rows, their
// stored preferences (both only when they changed), how many rows there are in all, and the Home versions of three viewers and of
// a caller without a token. rust/crates/accounts/src/viewer_writes.rs must do the same; `left` marks requests it
// must leave to Node (the test then carries on from Node's rows, with Node's half of the counters).
//
// The same requests then run in a second process as Node does them behind the front door
// (content/viewers.ts reads the table there) and must give the same, and that process checks the
// message that tells Node of Rust's writes (infra/viewerSync.ts).
// Run: node scripts/in-temp.mjs rust/tests/cases/gen-viewer-writes.ts
import assert from "node:assert/strict";
import { spawnSync } from "node:child_process";
import crypto from "node:crypto";
import fs from "node:fs";
import os from "node:os";
import path from "node:path";
import { fileURLToPath } from "node:url";

const SECRET = "test-secret-for-the-route-parity-cases-only-9876543210";
const SHARED = process.env.GEN_SHARED === "1";
const self = fileURLToPath(import.meta.url);
const here = path.dirname(self);
process.env.JWT_SECRET = SECRET;
process.env.SQLITE_DB_PATH = fs.mkdtempSync(path.join(os.tmpdir(), "pc-gen-viewer-writes-"));
if (SHARED) process.env.PORTALCAST_FRONT_TOKEN = crypto.randomBytes(32).toString("hex");

// The clock, before anything is loaded: Sequelize's timestamps and the 30 days read it.
const RealDate = Date;
const START = RealDate.UTC(2026, 11, 22, 10, 0, 0);
let clock = START;
class FakeDate extends RealDate {
  constructor(...args: any[]) { if (args.length === 0) super(clock); else super(...(args as [any])); }
  static now() { return clock; }
}
(globalThis as any).Date = FakeDate;

const text = (ms: number) => new RealDate(ms).toISOString().replace("T", " ").replace("Z", " +00:00");
const AT = text(START - 3_600_000);
const DAY = 86_400_000;
const js = (o: unknown) => JSON.stringify(o);
const BS = "\\";
const LINK = "http://cdn.example.invalid/play/abc?token=1&x=2";
const CV = "boot.7.0.0.2"; // any catalog version
const VERSIONS_OF = [1, 2, 6];

const USERS: { id: number; active: number | null; preferences: string | null }[] = [
  { id: 1, active: 1, preferences: js({ theme: "minimal", favorites: ["1", "2"], recentChannels: ["5"], custom: { "10": 1, "2": 2 } }) },
  { id: 2, active: 1, preferences: null },
  { id: 3, active: 0, preferences: js({ favorites: [] }) },
  { id: 4, active: 1, preferences: "not json" },
  { id: 5, active: 1, preferences: js(js({ favorites: ["1"] })) }, // text in the JSON column
  { id: 6, active: 1, preferences: js({ hiddenTitles: ["movie_1", 5, null, "series_2", "movie_1"], favorites: ["9"] }) },
  { id: 7, active: 1, preferences: js({ hiddenTitles: Array.from({ length: 1000 }, (_, i) => `movie_${i}`) }) },
  { id: 8, active: null, preferences: "[1,2]" },
];

interface Row { user: number; profile?: number; media: string; progress?: number | null; completed?: number | null; meta?: string | null; age?: number }
const ROWS: Row[] = [
  { user: 1, media: "10", progress: 100, meta: js({ catalogId: "movie_1", duration: 6000, type: "movie" }) },
  { user: 1, media: "11", progress: 100, meta: js({ catalogId: "movie_1", progressPercent: 90 }) },
  { user: 1, media: "old", progress: 5000, meta: js({ catalogId: "movie_2", duration: 6000 }), age: 40 * DAY },
  { user: 1, media: "oldlow", progress: 5, meta: js({ duration: 6000 }), age: 40 * DAY },
  { user: 1, media: "20", progress: 7, meta: js({ title: "No catalog id" }) }, // movie_20 or series_20
  { user: 1, profile: 9, media: "10", progress: 1, meta: js({ catalogId: "movie_1" }) }, // another profile
  { user: 2, media: "10", progress: 100, completed: 1, meta: js({ catalogId: "movie_1" }) },
  { user: 2, media: "nullmeta", progress: null, completed: null, meta: null },
  { user: 2, media: "7", progress: 3.25, meta: "{bad json" }, // movie_7 or series_7, its meta lost when marked
  { user: 2, media: "8", progress: 3, meta: js(js({ catalogId: "movie_8", a: 1 })) }, // encoded twice
  { user: 2, media: "9", progress: 3, meta: "null" },
  { user: 2, media: "raw", progress: 3, meta: ` { "catalogId" : "movie_30" , "n" : 1.0, "9": 1, "cmd":"rel/path" } ` },
  { user: 6, media: "odd", progress: 3, meta: js({ catalogId: 7 }) }, // a number: Node's to judge
  { user: 6, media: "x", progress: 3, meta: js({ catalogId: "movie_6" }) },
];
const TITLES: [string, string | null, string | null][] = [
  ["movie_1", "EN - One (2020)", "One"], ["movie_2", "Two", ""], ["movie_7", "", null], ["movie_8", "Eight \"8\" é", null], ["series_20", "Show", "Show"],
];

interface Case { name: string; method: "GET" | "PUT" | "POST" | "DELETE"; path: string; user: number; body?: string; left?: boolean; after?: number; active?: number | null }
const P = "/api/user/progress", W = "/api/user/watched", H = "/api/user/hidden", S = "/api/user/preferences";
const save = (name: string, body: unknown, more: Partial<Case> = {}): Case =>
  ({ name: `save: ${name}`, method: "PUT", path: P, user: 1, body: typeof body === "string" ? body : js(body), ...more });
const del = (name: string, media: string, more: Partial<Case> = {}): Case => ({ name: `remove: ${name}`, method: "DELETE", path: `${P}/${media}`, user: 1, ...more });
const mark = (name: string, id: string, more: Partial<Case> = {}): Case => ({ name: `watched: ${name}`, method: "PUT", path: `${W}/${id}`, user: 1, ...more });
const unmark = (name: string, id: string, more: Partial<Case> = {}): Case => ({ name: `not watched: ${name}`, method: "DELETE", path: `${W}/${id}`, user: 1, ...more });
const hide = (name: string, id: string, more: Partial<Case> = {}): Case => ({ name: `hide: ${name}`, method: "PUT", path: `${H}/${id}`, user: 1, ...more });
const show = (name: string, id: string, more: Partial<Case> = {}): Case => ({ name: `show: ${name}`, method: "DELETE", path: `${H}/${id}`, user: 1, ...more });
const prefs = (name: string, body: unknown, more: Partial<Case> = {}): Case =>
  ({ name: `preferences: ${name}`, method: "PUT", path: S, user: 1, body: typeof body === "string" ? body : js(body), ...more });
const row = (more: Record<string, unknown> = {}) => ({ mediaId: "m1", progress: 30, completed: false, meta: { duration: 6000, type: "movie", catalogId: "movie_50" }, ...more });

const CASES: Case[] = [
  // Positions, and who sees them.
  save("a new title", row()),
  save("the same again", row({ progress: 60.5 })),
  save("now watched (50 %)", row({ progress: 3000 })),
  save("still watched", row({ progress: 3030 })),
  save("back below", row({ progress: 30 })),
  save("completed", row({ completed: true })),
  save("completed again", row({ completed: true, progress: 5999 })),
  save("no longer completed", row({ completed: false, progress: 0 })),
  save("exactly 20 %", row({ progress: 1200 })),
  save("just below", row({ progress: 1199.9 })),
  save("a watched title after 40 days", { mediaId: "old", progress: 5100, completed: false, meta: { catalogId: "movie_2", duration: 6000 } }),
  save("and again", { mediaId: "old", progress: 5200, completed: false, meta: { catalogId: "movie_2", duration: 6000 } }),
  save("an unwatched one after 40 days", { mediaId: "oldlow", progress: 6, completed: false, meta: { duration: 6000 } }),
  save("watched, then 31 days pass", row({ mediaId: "m2", completed: true }), { user: 6 }),
  save("31 days later", row({ mediaId: "m2", completed: true }), { user: 6, after: 31 * DAY }),
  save("another viewer", row(), { user: 2 }),
  save("a user without an account row", row(), { user: 99 }),
  // The body's forms.
  save("number id", row({ mediaId: 12345 })),
  save("id true", row({ mediaId: true })),
  save("id zero", row({ mediaId: 0 })),
  save("no id", { progress: 5 }),
  save("empty id", row({ mediaId: "" })),
  save("null id", row({ mediaId: null })),
  save("list as id", row({ mediaId: ["a"] }), { left: true }),
  save("odd id", row({ mediaId: "a/b c:é \"q\" 日本 %41" })),
  save("long id", row({ mediaId: "x".repeat(400) })),
  save("id 007", row({ mediaId: "007" })),
  save("progress as text", row({ progress: "12.5" })),
  save("progress as spaced text", row({ progress: " 12 " })),
  save("progress empty text", row({ progress: "" })),
  save("progress spaces", row({ progress: "  " })),
  save("progress not a number", row({ progress: "abc" }), { left: true }),
  save("after a progress stored as text", row(), { left: true }),
  save("progress null", row({ progress: null })),
  save("progress true", row({ progress: true })),
  save("progress negative", row({ progress: -5 })),
  save("progress missing", { mediaId: "m1", completed: true, meta: {} }),
  save("progress a list", row({ progress: [5] }), { left: true }),
  save("completed as text", row({ completed: "no" })),
  save("completed 0", row({ completed: 0 })),
  save("completed empty list", row({ completed: [] })),
  save("no meta", { mediaId: "m1", progress: 1 }),
  save("meta null", row({ meta: null })),
  save("meta false", row({ meta: false })),
  save("meta 0", row({ meta: 0 })),
  save("meta empty text", row({ meta: "" })),
  save("meta text", row({ meta: js({ catalogId: "movie_1", progressPercent: 99 }) })),
  save("meta plain text", row({ meta: "hello" })),
  save("meta list", row({ meta: [1, { a: 2 }] })),
  save("meta number", row({ meta: 4.5 })),
  save("meta empty", row({ meta: {} })),
  save("meta key order", `{"mediaId":"m1","progress":1,"meta":{"b":1,"10":2,"2":3,"a":{"5":1,"1":2,"z":[1,2.50,null,true]}}}`),
  save("a key twice", `{"mediaId":"m1","progress":1,"progress":2,"meta":{}}`),
  save("numbers as Kotlin writes them", `{"mediaId":"m1","progress":1.23456E4,"completed":false,"meta":{"duration":6000.0,"timestamp":1797933600250,"big":1.0E7,"zero":-0.0,"small":1.0E-4}}`),
  save("a number JavaScript writes with an exponent", `{"mediaId":"m1","progress":1,"meta":{"n":1e300,"m":-1.5E-9}}`),
  save("a first moment", `{"mediaId":"m1","progress":5.0E-7,"meta":{"duration":6000.0}}`),
  save("a first moment as text", row({ progress: "5e-7" })),
  save("escapes", `{"mediaId":"m1","progress":1,"meta":{"t":"${BS}u0041${BS}/${BS}u00e9${BS}ud83d${BS}ude00${BS}u000a${BS}u001f${BS}t "}}`),
  save("half a surrogate", `{"mediaId":"m1","progress":1,"meta":{"t":"${BS}ud800"}}`),
  save("after a row with half a surrogate", row()),
  save("spaces", ` {\n "mediaId" : "m1" ,\t"progress" : 1 , "meta" : { "a" : [ 1 , 2 ] } } `),
  save("extra fields", row({ updatedAt: "x", backdrop_path: "y", userId: 2, profileId: 9 })),
  save("not JSON", `{"mediaId":`, { left: true }),
  save("a list as body", `[1]`, { left: true }),
  save("null as body", `null`, { left: true }),
  save("nothing as body", ``, { left: true }),
  save("__proto__", `{"mediaId":"m1","progress":1,"meta":{"__proto__":{"a":1}}}`, { left: true }),
  // Stream links are stored sealed.
  save("a stream link", row({ meta: { catalogId: "movie_50", cmd: LINK, z: 1 } })),
  save("a link with a player name", row({ meta: { cmd: `ffmpeg ${LINK}` } })),
  save("a link after spaces, in capitals", row({ meta: { a: 1, cmd: `  FFRT   HTTPS://CDN.example.invalid/é` } })),
  save("a sealed link", row({ meta: { cmd: "sealed:AAAA" } })),
  save("a relative link", row({ meta: { cmd: "/media/file_12.mpg" } })),
  save("a link inside text", row({ meta: { cmd: `see ${LINK}` } })),
  save("a link that is not text", row({ meta: { cmd: 5 } })),
  save("a null link", row({ meta: { cmd: null } })),
  // Removing.
  del("one", "m1"),
  del("one that is gone", "m1"),
  del("a watched one", "old"),
  del("an encoded id", encodeURIComponent("a/b c:é \"q\" 日本 %41")),
  del("the id of another viewer", "nullmeta"),
  del("bad encoding", "%E0%A4%A", { left: true }),
  // Mark as watched, and not.
  mark("two open rows and a title", "movie_1"),
  mark("again", "movie_1"),
  mark("a title with an empty short name", "movie_2"),
  mark("a title not in the catalog", "movie_999"),
  mark("a row without a catalog id", "series_20"),
  mark("a row whose meta is not JSON", "movie_7", { user: 2 }),
  mark("a row whose meta is encoded twice", "series_8", { user: 2 }),
  mark("a row whose meta is null", "movie_9", { user: 2 }),
  mark("a row without meta", "movie_nullmeta", { user: 2 }),
  mark("a row with spaces in its meta", "movie_30", { user: 2 }),
  mark("not an id", "tt123"),
  mark("an id with a space", "movie_a%20b"),
  mark("a viewer with a catalog id that is a number", "movie_6", { user: 6, left: true }),
  unmark("a marked title", "movie_1"),
  unmark("again", "movie_1"),
  unmark("a title without rows", "series_404"),
  unmark("a guess", "movie_9", { user: 2 }),
  unmark("not an id", "movie_"),
  // Not interested.
  { name: "hidden: none", method: "GET", path: H, user: 1 },
  { name: "hidden: repeats and odd values", method: "GET", path: H, user: 6 },
  { name: "hidden: preferences that are not JSON", method: "GET", path: H, user: 4, left: true },
  { name: "hidden: no account row", method: "GET", path: H, user: 99 },
  hide("the first", "movie_1"),
  hide("a second", "series_2"),
  hide("the first again", "movie_1"),
  hide("no preferences yet", "movie_5", { user: 2 }),
  hide("a list with odd values", "movie_3", { user: 6 }),
  hide("a full list", "series_1", { user: 7 }),
  hide("no account row", "movie_1", { user: 99 }),
  hide("not an id", "x"),
  hide("preferences that are not JSON", "movie_1", { user: 4, left: true }),
  hide("preferences that are text", "movie_1", { user: 5, left: true }),
  hide("preferences that are a list", "movie_1", { user: 8, left: true }),
  show("one of two", "movie_1"),
  show("one that is not there", "movie_77"),
  show("the last", "series_2"),
  // Preferences.
  prefs("a known key keeps its place", { theme: "console", favorites: ["3"] }),
  prefs("new keys go last, in the server's order", { videoFitMode: "cover", preferredContentType: "tv", recentSearches: ["x \"y\" é"] }),
  prefs("unknown keys and theme are dropped", { theme: "glitter", admin: true, hiddenTitles: ["movie_1"], custom: 1 }),
  prefs("theme that is not text", { theme: { a: 1 } }),
  prefs("null values are kept", { lastSelectedCategory: null, favorites: null }),
  prefs("nested keys in JavaScript's order", `{"categoryOrder":{"b":[1],"10":["x"],"2":[]},"pinnedCategories":{"movie":[1.50]}}`),
  prefs("half a surrogate", `{"recentSearches":["cut ${BS}uD83D"]}`),
  prefs("nothing", {}),
  prefs("leagues", { sportsLeagues: ["NBA ", "nba", "nope", "ipl"] }, { left: true }),
  prefs("the first ones", { favorites: ["1"] }, { user: 2 }),
  prefs("an account turned off", { favorites: ["1"] }, { user: 3 }),
  prefs("isActive null", { favorites: ["1"] }, { user: 8 }),
  prefs("no account row", { favorites: ["1"] }, { user: 99 }),
  prefs("stored text", { favorites: ["1"] }, { user: 5, left: true }),
  prefs("stored preferences not JSON", { favorites: ["1"] }, { user: 4, left: true }),
  prefs("a list as body", "[1]", { left: true }),
  // A mark outlives a save that does not know of it (viewers.ts keepMarks).
  save("kept: finished", row({ mediaId: "k1", completed: true })),
  save("kept: watched again", row({ mediaId: "k1" })),
  save("kept: and on", row({ mediaId: "k1", progress: 60 })),
  save("kept: the app says not watched", row({ mediaId: "k1", meta: { watched: false, a: 1 } })),
  save("kept: without a meta", { mediaId: "k1", progress: 1 }),
  save("kept: finished again", row({ mediaId: "k1", completed: true })),
  save("kept: a meta that is not an object", row({ mediaId: "k1", meta: "hello" })),
  save("kept: the text said nothing", row({ mediaId: "k1" })),
  save("kept: watched said by the app alone", row({ mediaId: "k2", meta: { watched: true } })),
  save("kept: an app that does not", row({ mediaId: "k2" })),
  save("kept: watched that is not true", row({ mediaId: "k3", meta: { watched: "yes" } })),
  save("kept: nothing to keep", row({ mediaId: "k3" })),
  save("kept: a marked row whose meta was encoded twice", row({ mediaId: "8" }), { user: 2 }),
  save("kept: also watched", row({ mediaId: "s1", meta: { alsoWatched: ["b", "é \"q\"", 5, "b"] } })),
  save("kept: an app without the list", row({ mediaId: "s1" })),
  save("kept: both lists", row({ mediaId: "s1", meta: { alsoWatched: ["c", "b", null], z: 1 } })),
  save("kept: a list that is none", row({ mediaId: "s1", completed: true, meta: { alsoWatched: "c" } })),
  save("kept: a long list", row({ mediaId: "s2", meta: { alsoWatched: Array.from({ length: 1999 }, (_, i) => `e${i}`) } })),
  save("kept: a list that is full", row({ mediaId: "s2", meta: { alsoWatched: ["x", "e1", "y", "z"] } })),
  del("a long list", "s2"),
  del("a mark", "k1"),
  save("kept: nothing after it was removed", row({ mediaId: "k1" })),
  save("kept: finished, then the title marked not watched", row({ mediaId: "k1", completed: true })),
  unmark("a finished title", "movie_50"),
  save("kept: nothing after not watched", row({ mediaId: "k1" })),
  // Older web apps finished an episode by writing "play the next one" into its own row.
  ...([
    ["text ids", "h1", { itemId: "h1", playbackFileId: "h2", type: "series", mediaId: "h2" }, 0],
    ["number ids", "71", { itemId: 71, playbackFileId: 72, is_series: 1 }, 2],
    ["further on", "h3", { itemId: "h3", playbackFileId: "h4", type: "series" }, 2.5],
    ["the next one's own row", "h5", { itemId: "h1", playbackFileId: "h5", type: "series" }, 0],
    ["the same file", "h6", { itemId: "h6", playbackFileId: "h6", type: "series" }, 0],
    ["no next one", "h7", { itemId: "h7", playbackFileId: "", type: "series" }, 0],
    ["a movie", "h8", { itemId: "h8", playbackFileId: "h9", type: "movie" }, 0],
    ["a number that is not whole", "7.5", { itemId: 7.5, playbackFileId: 8, type: "series" }, 0],
  ] as [string, string, object, number][]).flatMap(([name, mediaId, meta, progress]) => [
    save(`handed over: ${name}`, { mediaId, progress, completed: false, meta }),
    save(`handed over: ${name}, watched again`, { mediaId, progress: 60, completed: false, meta: { type: "series" } }),
  ]),
  // Which episode a kept mark belongs to.
  ...([
    ["in progress again", { itemId: "c", playbackFileId: "c" }, false],
    ["finished again", { itemId: "c", playbackFileId: "c" }, true],
    ["handed over", { itemId: "c", playbackFileId: "d", type: "series" }, false],
    ["only the file's playback id", { playbackFileId: "c" }, false],
    ["another file", { itemId: "d", playbackFileId: "d" }, false],
    ["no file", {}, false],
    ["its own card", { itemId: "c", episodeCardId: "n2" }, false],
    ["an empty card", { itemId: "c", episodeCardId: "" }, false],
  ] as [string, object, boolean][]).flatMap(([name, meta, completed], i) => [
    save(`card: finished ${i}`, { mediaId: `c${i}`, progress: 60, completed: true, meta: { itemId: "c", playbackFileId: "c", episodeCardId: i === 1 ? 77 : "n1" } }),
    save(`card: ${name}`, { mediaId: `c${i}`, progress: 30, completed, meta }),
  ]),
  save("card: not watched", { mediaId: "c9", progress: 60, completed: false, meta: { itemId: "c", episodeCardId: "n1" } }),
  save("card: not watched, on", { mediaId: "c9", progress: 90, completed: false, meta: { itemId: "c" } }),
  // Rows of a show's episodes that name only the show.
  save("of a show: finished", { mediaId: "f1", progress: 60, completed: true, meta: { mediaId: "300", itemId: "f1", type: "series", title: "Twin" } }),
  save("of a show: a number", { mediaId: "f2", progress: 60, completed: false, meta: { mediaId: 300, is_series: 1, title: "Twin" } }),
  save("of a show: another with its title", { mediaId: "f3", progress: 60, completed: true, meta: { mediaId: "301", type: "series", title: "Twin" } }),
  save("of a show: a movie", { mediaId: "f4", progress: 60, completed: true, meta: { mediaId: "300", type: "movie", title: "Twin" } }),
  unmark("a movie with the show's number", "movie_300"),
  unmark("a show's episodes", "series_300"),
  // Clear history.
  save("before clearing", row({ completed: true })),
  { name: "clear: with history", method: "POST", path: "/api/user/clear-history", user: 1 },
  { name: "clear: nothing left", method: "POST", path: "/api/user/clear-history", user: 1, body: "{}" },
  { name: "clear: no recent channels yet, an odd catalog id", method: "POST", path: "/api/user/clear-history", user: 6 },
  { name: "clear: no account row", method: "POST", path: "/api/user/clear-history", user: 99 },
  // Without an active profile: rows go to profile 1, and everyone has the common version.
  save("no active profile", row({ completed: true }), { active: null }),
  mark("no active profile", "movie_1"),
  hide("no active profile", "movie_4"),
  save("active again", row(), { active: 2 }),
];

async function main() {
  const { initDB, sequelize } = await import("../../../src/db");
  await initDB();
  const { loadSettings, saveSetting } = await import("../../../src/config/settings");
  await loadSettings();
  await saveSetting("catalogSnapshot", false);
  const run = (sql: string, replacements: unknown[] = []) => sequelize.query(sql, { replacements });
  const rows = async (sql: string, replacements: unknown[] = []) => (await sequelize.query(sql, { replacements }))[0] as Record<string, any>[];
  for (const [id, name, isActive] of [[1, "one", 0], [2, "two", 1]]) await run("INSERT INTO config_profiles (id, name, config, isActive, isEnabled, createdAt, updatedAt) VALUES (?, ?, '{}', ?, 1, ?, ?)", [id, name, isActive, AT, AT]);
  for (const u of USERS) await run("INSERT INTO users (id, email, role, isActive, preferences, createdAt, updatedAt) VALUES (?, ?, 'user', ?, ?, ?, ?)", [u.id, `u${u.id}@example.invalid`, u.active, u.preferences, AT, AT]);
  for (const r of ROWS) {
    const at = text(START - 3_600_000 - (r.age ?? 0));
    await run("INSERT INTO user_progress (userId, profileId, mediaId, progress, completed, meta, createdAt, updatedAt) VALUES (?, ?, ?, ?, ?, ?, ?, ?)",
      [r.user, r.profile ?? 2, r.media, r.progress === undefined ? 1 : r.progress, r.completed === undefined ? 0 : r.completed, r.meta ?? null, at, at]);
  }
  for (const [id, name, short] of TITLES) await run("INSERT INTO content_meta (id, type, name, trimmedName, createdAt, updatedAt) VALUES (?, ?, ?, ?, ?, ?)", [id, id.split("_")[0], name, short, AT, AT]);
  const tables = {
    config_profiles: await rows("SELECT id, name, config, isActive, isEnabled FROM config_profiles"),
    users: await rows("SELECT id, isActive, preferences, createdAt, updatedAt FROM users"),
    user_progress: await rows("SELECT * FROM user_progress"),
    content_meta: await rows("SELECT id, type, name, trimmedName FROM content_meta"),
  };

  const Hapi = await import("@hapi/hapi");
  const { userRoutes } = await import("../../../src/routes/account/user");
  const { createJWT } = await import("../../../src/auth/jwt");
  const { ConfigProfile } = await import("../../../src/models/ConfigProfile");
  const viewers = await import("../../../src/content/viewers");
  const { homeAnswerVersion, homeAnswerParts, homeStampParts } = await import("../../../src/infra/answerVersion");
  const { socketService } = await import("../../../src/services/SocketService");
  const pushed: { user: number; preferences: string }[] = [];
  socketService.broadcastPreferencesChanged = (user: number, preferences: unknown) => { pushed.push({ user, preferences: js(preferences) }); };
  const heard: string[] = [];
  viewers.onViewerChange((u, p) => heard.push(`${u}:${p}`));
  const server = Hapi.server({ port: 0 });
  server.route(userRoutes);
  const { registerViewerSync } = await import("../../../src/infra/viewerSync");
  registerViewerSync(server);
  await viewers.viewersReady();

  const versions = async () => [...(await Promise.all(VERSIONS_OF.map((u) => homeAnswerVersion(CV, u)))), await homeAnswerVersion(CV)];
  const first = await homeStampParts();
  const cases = [];
  for (const [i, c] of CASES.entries()) {
    clock = (i ? clock : START) + 1000 + (c.after ?? 0);
    if (c.active !== undefined) for (const p of await ConfigProfile.findAll()) await p.update({ isActive: p.id === c.active });
    pushed.length = heard.length = 0;
    const headers: Record<string, string> = { authorization: `Bearer ${createJWT({ userId: c.user, role: "user" }, 3600)}` };
    if (c.body !== undefined) headers["content-type"] = "application/json";
    const res = await server.inject({ method: c.method, url: c.path, headers, payload: c.body });
    const { rest: _rest, catalogGen: _gen, ...parts } = await homeStampParts();
    cases.push({
      ...c, now: clock, status: res.statusCode, answer: res.payload, noStore: res.headers["cache-control"] === "private, no-store",
      rows: await rows("SELECT * FROM user_progress WHERE userId = ? ORDER BY profileId, mediaId", [c.user]),
      total: (await rows("SELECT COUNT(*) AS n FROM user_progress"))[0].n,
      account: (await rows("SELECT preferences, updatedAt FROM users WHERE id = ?", [c.user]))[0] ?? null,
      versions: await versions(), parts, pushed: [...pushed], heard: heard.length > 0,
    });
  }
  if (SHARED) await sharedChecks();
  return { secret: SECRET, catalogVersion: CV, versionsOf: VERSIONS_OF, tables, first, cases };

  // Behind the front door: rows Rust wrote are seen without a word, and its message moves the
  // versions once, whatever order it comes in.
  async function sharedChecks() {
    const { hiddenFor } = await import("../../../src/content/notInterested");
    const call = process.env.PORTALCAST_FRONT_TOKEN!;
    const tell = (payload: unknown, header: Record<string, string> = { "x-portalcast-call": call }) =>
      server.inject({ method: "POST", url: "/__front/viewer-changed", headers: header, payload: payload as object });
    const before = await versions();
    const node = await homeStampParts();

    // As Rust would: straight into the tables.
    await run("INSERT INTO user_progress (userId, profileId, mediaId, progress, completed, meta, createdAt, updatedAt) VALUES (1, 2, 'from-rust', 5, 1, '{}', ?, ?)", [text(clock), text(clock)]);
    await run("UPDATE users SET preferences = ? WHERE id = 1", [js({ hiddenTitles: ["movie_42"] })]);
    assert.ok((await viewers.progressRows(1, 2)).some((r) => r.mediaId === "from-rust"));
    await viewers.recentProgress(1, 2, 5);
    assert.ok(viewers.allViewerRows().some((v) => v.rows.some((r) => r.mediaId === "from-rust")));
    assert.deepEqual([...(await hiddenFor(1))], ["movie_42"]);

    const message = { generation: 3, watched: 1, hidden: 1, own: { "1:2": 3 }, preferences: [1] };
    for (const header of [{}, { "x-portalcast-call": "1" }, { "x-portalcast-call": call.slice(1) + "0" }, { "x-portalcast-front": call }] as Record<string, string>[]) {
      assert.equal((await tell(message, header)).statusCode, 404);
    }
    for (const bad of [{}, { ...message, own: { "1": 1 } }, { ...message, own: { "1:2": -1 } }, { ...message, preferences: 1 }, { ...message, watched: "1" }]) {
      assert.equal((await tell(bad)).statusCode, 400);
    }
    assert.deepEqual(await versions(), before, "refused messages change nothing");
    pushed.length = heard.length = 0;
    assert.equal((await tell(message)).statusCode, 200);
    const after = await versions();
    for (const i of after.keys()) assert.notEqual(after[i], before[i]);
    assert.deepEqual(heard, ["1:2"]);
    assert.deepEqual(pushed, [{ user: 1, preferences: js({ hiddenTitles: ["movie_42"] }) }]);
    await tell(message); // twice
    await tell({ generation: 1, watched: 0, hidden: 0, own: { "1:2": 1 }, preferences: [] }); // late
    assert.deepEqual(await versions(), after);
    assert.deepEqual(await homeStampParts(), node, "the stamp's parts are Node's half alone");
    const parts = (await homeAnswerParts(CV))!;
    for (const [i, u] of VERSIONS_OF.entries()) assert.equal(`${parts.head}${parts.own[u] ?? 0}${parts.tail}`, after[i]);
    // A write of Node's own now adds to the sum.
    await viewers.saveProgress(1, 2, "node-too", 1, false, {});
    const [own] = (await versions()).map((v) => v.split(".")[6]);
    assert.equal(Number(own), Number(after[0].split(".")[6]) + 1);
  }
}

/** Without what differs between two runs: sealed links (random) and where the counters began. */
function comparable(data: any) {
  const secretFree = (s: string) => s.replace(/sealed:[A-Za-z0-9+/=]{30,}/g, "sealed");
  return data.cases.map(({ versions, parts, ...c }: any) => ({
    ...JSON.parse(secretFree(js(c))),
    moved: { generation: parts.generation - data.first.generation, load: parts.load - data.first.load, own: parts.own, watched: parts.watched, hidden: parts.hidden },
    different: new Set(versions).size,
  }));
}

main().then((data) => {
  if (SHARED) {
    fs.writeFileSync(process.env.GEN_OUT!, js(data));
    return;
  }
  const out = path.join(process.env.SQLITE_DB_PATH!, "shared.json");
  const child = spawnSync("npx", ["tsx", `"${self}"`], { shell: true, stdio: "inherit", env: { ...process.env, GEN_SHARED: "1", GEN_OUT: out } });
  assert.equal(child.status, 0, "the run behind the front door failed");
  assert.deepEqual(comparable(JSON.parse(fs.readFileSync(out, "utf8"))), comparable(data));
  const last = new Map<string, string>();
  const changed = (key: string, value: unknown) => { const now = js(value); const is = last.get(key) !== now; last.set(key, now); return is; };
  const lines = data.cases.map((c) => js({ ...c, rows: changed(`rows ${c.user}`, c.rows) ? c.rows : undefined, account: changed(`account ${c.user}`, c.account) ? c.account : undefined })).join(",\n");
  const { cases: _cases, ...head } = data;
  fs.writeFileSync(path.join(here, "viewer-writes.json"), `${js(head).slice(0, -1)},"cases":[\n${lines}\n]}\n`);
  console.log(`${data.cases.length} cases, ${data.cases.filter((c) => c.left).length} left to Node; the same behind the front door`);
}).then(() => process.exit(0), (e) => { console.error(e); process.exit(1); });
