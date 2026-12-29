// Writes rust/tests/cases/catalog-build.json and the snapshot files it names
// (rust/tests/cases/catalog-build/*.bin): small databases with invented titles, given as SQL, and the
// exact file Node builds from each (src/content/catalog/builder.ts and format.ts). rust/crates/titles/src/catalog_build.rs
// must write the same bytes. A large file is kept as its SHA-1 only.
//   fails: true          Node's build fails too, or (node: true) it is one Rust leaves to Node.
// Run: node scripts/in-temp.mjs rust/tests/cases/gen-catalog-build.ts
import crypto from "crypto";
import fs from "fs";
import os from "os";
import path from "path";
import zlib from "zlib";
import sqlite3 from "sqlite3";

const temp = fs.mkdtempSync(path.join(os.tmpdir(), "pc-gen-catalog-build-"));
process.env.SQLITE_DB_PATH = temp;
const here = path.dirname(new URL(import.meta.url).pathname.replace(/^\/([A-Za-z]:)/, "$1"));
const BUILT_AT = "2026-12-22T00:00:00.000Z";
const q = (s: string) => `'${s.replace(/'/g, "''")}'`;
const blob = (json: string) => `X'${zlib.deflateSync(Buffer.from(json)).toString("hex")}'`;

type Kind = "text" | "num" | "date";
const columns = (text: string[], nums: string[], dates: string[]) => [
  ...text.map((name) => ({ name, kind: "text" as Kind })),
  ...dates.map((name) => ({ name, kind: "date" as Kind })),
  ...nums.map((name) => ({ name, kind: "num" as Kind })),
];

/** Tables without declared types: every value stays stored as it is given. */
const BARE = [
  "CREATE TABLE content_meta (id, type, name, overview, groupKey, enrichedAt, tmdbId, rating, runtime);",
  ...["content_genres", "content_countries", "content_themes"].map((t) => `CREATE TABLE ${t} (contentId, value);`),
  "CREATE TABLE people (id INTEGER PRIMARY KEY, tmdbPersonId, name, photo, biography, knownFor, birthday, deathday, placeOfBirth, detailsCheckedAt);",
  "CREATE TABLE title_people (titleKey, personId, kind, role, sortOrder);",
  "CREATE TABLE xtream_cache (key TEXT PRIMARY KEY, value);",
];
const LOG = "CREATE TABLE catalog_changes (seq INTEGER PRIMARY KEY AUTOINCREMENT, tbl TEXT, key TEXT);";
const BARE_COLUMNS = columns(["id", "type", "name", "overview", "groupKey"], ["tmdbId", "rating", "runtime"], ["enrichedAt"]);
const title = (v: Partial<Record<"rowid" | "id" | "type" | "name" | "overview" | "groupKey" | "enrichedAt" | "tmdbId" | "rating" | "runtime", string>>) =>
  `INSERT INTO content_meta (${Object.keys(v).join(", ")}) VALUES (${Object.values(v).join(", ")});`;

const DATES = [
  "2026-10-20 12:34:56.789 +00:00", "2026-10-20 12:34:56.789 -0530", "2026-10-20 12:34:56.789 +05:30", "2026-10-20 12:34:56", "2026-10-20 12:34",
  "2026-10-20 12:34:56.7", "2026-10-20 12:34:56.123456789 +00:00", "2026-10-20T12:34:56.789Z", "2026-10-20T12:34:56.789+02:00", "2026-10-20T12:34:56+0200",
  "2026-10-20", "", "Invalid date", "2026-02-30 00:00:00.000 +00:00", "1969-12-31 23:59:59.999 +00:00", "0001-01-01 00:00:00", "2024-02-29 23:59:59.999 Z",
];

/** Odd JSON, as a provider might send it: written here as text, not by JSON.stringify. */
const ODD_LIST = String.raw`
 [ {"num":1.0,"name":"Spider-Man & Co","stream_id":1,"rating":7.50,"year":"2002-05"},
 {"stream_id":"1","name":"Spider-Man & Co","num":1e0} , null, true, "just text", 12e-9, -0, [1,[2,null,"x"]], {},
 {"name":"Dup","name":"Café ＆ ﬁnal","stream_id":2,"stream_id":3,"10":"ten","2":"two","01":"no index","4294967295":0,"4294967294":1},
 {"name":null,"year":null,"stream_id":null}, {"name":42,"year":1999,"stream_id":4.50}, {"name":["A","B",null],"year":[2001],"stream_id":[7,null,["8"]]},
 {"name":{"a":1},"year":"20","stream_id":{"b":2}}, {"name":true,"stream_id":false,"year":"１９９９"},
 {"name":"\u0041\u00e9\ud83d\ude00 \ud800 half \/ \b\f\n\r\t\u0001\u001f\u007f\"\\","stream_id":12345678901234567890,"\u006bey \"q\"":"\udc00\ud83dx"},
 {"name":"Nested","stream_id":1e21,"deep":{"b":[{"3":1,"1":{"z":1,"a":2,"z":[ ]}}],"a":0.1e-7,"c":-1.5E+3,"d":123456789012345678,"e":0.30000000000000004}},
 {"__proto__":{"x":1},"constructor":"c","name":"Proto","stream_id":"9"},
 {"name":"the the the","year":"2024","stream_id":10},{"name":"L’Été – 日本 İstanbul Straße","year":"20244","stream_id":11},{"stream_id":12},{"name":"","stream_id":""}
 ] `;

const odd = [
  ...BARE, LOG,
  // Rows not in the order they are written; ids of every type; an order that differs between UTF-8 and UTF-16.
  title({ rowid: "50", id: q("movie_1"), type: q("movie"), name: q("Zeta"), overview: q("A plot long enough to cross the end of a chunk, for sure and certain, twice over even, as chunks are 128 bytes."), groupKey: q("movie:zeta"), tmdbId: "603", rating: "7.25", runtime: "136" }),
  title({ rowid: "3", id: q("movie_\u{1f600}"), type: q("movie"), name: q("Ünïcödé 🎬"), overview: "''", groupKey: q("movie:b"), tmdbId: "603", rating: "0.1 + 0.2", runtime: "' 90 '" }),
  title({ rowid: "4", id: q("movie_\ue000"), type: q("series"), name: q("\ufeffstarts with a mark"), groupKey: q("movie:zeta"), tmdbId: "603", rating: "'abc'", runtime: "''" }),
  title({ rowid: "5", id: "7", type: "NULL", name: "1e21", overview: "1.5e-7", tmdbId: "'604'", rating: "9e999", runtime: "-1" }),
  title({ rowid: "6", id: "1.5", type: q("Series"), name: "9007199254740993", overview: "-12345678901", tmdbId: "-3", rating: "'1e3'", runtime: "2147483647" }),
  title({ rowid: "7", id: "NULL", type: "8", name: "0.1", overview: "123456789.125", rating: "'.5'", runtime: "'5.'" }),
  title({ rowid: "8", id: q("movie_3"), type: q("series"), name: "'nul' || char(0) || 'inside'", overview: "CAST(X'41C328E282FFEDA08042' AS TEXT)", groupKey: q("movie:b"), tmdbId: "603", rating: "' -Infinity '", runtime: "'+7'" }),
  title({ rowid: "9", id: q("series_5"), type: q("series"), name: q("tab\tline\nquote\"back\\slash\u0001\u007f\u2028"), overview: q("x".repeat(128)), groupKey: "''", tmdbId: "3000000000", rating: "'--1'", runtime: "-2147483647" }),
  title({ rowid: "10", id: q("movie_9"), type: q("movie"), name: q("Zeta"), overview: q("x".repeat(128)), groupKey: "NULL", tmdbId: "NULL", rating: "-0.0", runtime: "'\u00a07\u3000'" }),
  title({ rowid: "11", id: q("movie_undefined"), type: q("movie"), name: q("Named by nothing") }),
  title({ rowid: "12", id: q("movie_7,,8"), type: q("movie"), name: q("Named by a list") }),
  ...DATES.map((d, i) => title({ rowid: String(100 + i), id: q(`movie_d${i}`), type: q("movie"), enrichedAt: q(d) })),
  title({ rowid: "130", id: q("movie_4.5"), type: q("movie"), name: q("Kept as text") }),
  // Tags: NULL and "null" are one value; numbers and texts too; titles that are gone.
  ...[["'movie_1'", "'Drama'"], ["'movie_9'", "NULL"], ["'movie_1'", "'null'"], ["'gone_1'", "'Never'"], ["7", "5"], ["'7'", "'5'"], ["NULL", "'Action'"], ["'series_5'", "'Drama'"], ["'movie_1'", "'Drama'"], ["'movie_3'", "'ドラマ'"]]
    .map(([c, v]) => `INSERT INTO content_genres VALUES (${c}, ${v});`),
  "INSERT INTO content_countries VALUES ('movie_3', 'IN'), ('movie_1', 'US'), ('movie_1', 'IN');",
  // People: out of order, one numbered 0, details of every shape.
  ...[["9", "31", "'Zoë \u{1f3ac} O’Hara'", "'/z.jpg'", "NULL", "NULL"], ["0", "NULL", "'Nobody Zero'", "NULL", "NULL", "NULL"], ["2", "6384", "'Ana de Exemplo'", "''", "'A long biography, long enough to need a chunk of its own or nearly, as chunks here are small.'", "'Acting'"],
    ["-4", "7", "'Minus Four'", "'/z.jpg'", "''", "NULL"], ["12", "9007199254740993", "'日本 太郎'", "NULL", "NULL", "3"], ["15", "8", "''", "NULL", "NULL", "NULL"], ["16", "1.0", "'ana  DE-exemplo'", "NULL", "NULL", "NULL"]]
    .map((p) => `INSERT INTO people (id, tmdbPersonId, name, photo, biography, knownFor) VALUES (${p.join(", ")});`),
  // Credits: ties in every column, orders as text and fractions, a kind nobody knows, people who are gone.
  ...[["'movie:603'", "2", "'cast'", "'Trinity'", "1"], ["'movie:603'", "9", "'cast'", "'b'", "0"], ["'movie:603'", "9", "'cast'", "'a'", "0"], ["'movie:603'", "9", "'cast'", "NULL", "0"], ["'movie:603'", "9", "'cast'", "''", "0"],
    ["'movie:603'", "9", "'director'", "NULL", "0"], ["'movie:603'", "77", "'cast'", "'Gone'", "2"], ["'series_7'", "2", "'creator'", "NULL", "'x'"], ["'series_7'", "NULL", "'writer'", "'Nobody'", "2.9"], ["'series_7'", "-4", "'cast'", "5", "40000"],
    ["NULL", "12", "'cast'", "'Self'", "9"], ["'movie:\u{1f600}'", "12", "'cast'", "'Self'", "10"], ["'movie:\ue000'", "12", "NULL", "'Self'", "NULL"], ["'series:1399'", "2", "'cast'", "'Trinity'", "-1"], ["'movie:9'", "15", "'producer'", "NULL", "4294967296"],
    ["'series:1399'", "16", "'toString'", "'x'", "3"], ["'movie:9'", "15", "'director'", "NULL", "0"], ["'movie:9'", "16", "'cast'", "'Mum'", "0"], ["'movie:9'", "'2'", "'cast'", "'Mum'", "0"]]
    .map((c) => `INSERT INTO title_people VALUES (${c.join(", ")});`),
  `INSERT INTO xtream_cache VALUES ('vod_streams_10', ${q(ODD_LIST)});`,
  `INSERT INTO xtream_cache VALUES ('vod_streams_11', ${blob(`[{"name":"Packed","stream_id":3},{"stream_id":3,"name":"Packed too"}]`)});`,
  // Not lists: passed over, whatever they began with.
  `INSERT INTO xtream_cache VALUES ('vod_streams_12', ${q(`[{"name":"Cut","stream_id":1,"never":1},`)});`,
  "INSERT INTO xtream_cache VALUES ('vod_streams_13', '{\"name\":\"An object\"}'), ('vod_streams_14', NULL), ('vod_streams_15', 5), ('vod_streams_16', ''), ('vod_streams_17', '[] x'), ('vod_streams_18', '[]');",
  `INSERT INTO xtream_cache VALUES ('vod_streams_19', ${blob("not a list")}), ('vod_streams_20', ${q("\ufeff[1]")});`,
  `INSERT INTO xtream_cache VALUES ('series_list_é', ${q(`[{"series_id":5,"name":"Show & Tell","year":2020},{"series_id":"5","year":"2020","name":"Show Tell"},{"name":"Bytes ","stream_id":5}]`)});`,
  `INSERT INTO xtream_cache VALUES ('series_list_21', CAST(X'5B7B2273657269657369645F223A312C226E616D65223A2241C328227D5D' AS TEXT));`,
  "INSERT INTO catalog_changes (tbl, key) VALUES ('title', 'movie_1'), ('list', 'x'), ('tags', 'movie_1');",
  "DELETE FROM catalog_changes WHERE seq = 2;",
];
const ODD_GENRES = { movie: ["10", "11", "12", "13", "14", "15", "16", "17", "18", "19", "20", "404", "10"], series: ["é", "21"] };

/** Enough of everything for the tables here to grow and text to leave memory; whole numbers throughout. */
const N = "WITH RECURSIVE n(i) AS (SELECT 1 UNION ALL SELECT i + 1 FROM n WHERE i < ";
const packedList = JSON.stringify(Array.from({ length: 3000 }, (_, i) => ({ num: i, name: `Packed ${i * 7919 % 3001} of the ${i % 50} (${1950 + (i % 75)})`, stream_id: i * 3, stream_icon: `http://portal.invalid/images/${i % 900}/poster.jpg`, year: String(1950 + (i % 75)) })));
const large = [
  ...BARE, LOG,
  `${N}6000) INSERT INTO content_meta SELECT 'movie_' || i, CASE i % 5 WHEN 0 THEN 'series' ELSE 'movie' END, 'Film ' || (i % 2500) || ' part ' || (i % 7), 'Plot number ' || (i % 4000) || ' ' || substr(hex(zeroblob(200)), 1, i % 300), 'movie:film ' || (i % 2500), '2026-10-20 12:34:' || printf('%02d', i % 60), i % 1700, i % 11, 100000 - i FROM n;`,
  `${N}9000) INSERT INTO content_genres SELECT 'movie_' || (i * 13 % 6100), 'Genre ' || (i % 40) FROM n;`,
  `${N}5000) INSERT INTO people (id, tmdbPersonId, name, photo) SELECT i * 2, i, 'Person ' || (i * 7919 % 5003) || ' Name' || (i % 300), '/p' || (i % 3000) || '.jpg' FROM n;`,
  `${N}20000) INSERT INTO title_people SELECT 'movie:' || (i * 31 % 1700), (i * 17 % 5100) * 2, CASE i % 9 WHEN 0 THEN 'director' WHEN 1 THEN 'writer' ELSE 'cast' END, 'Role ' || (i % 6000), i % 30 FROM n;`,
  `${N}4000) INSERT INTO xtream_cache SELECT 'vod_streams_1', json_group_array(json_object('num', i, 'name', 'Film ' || (i % 2500) || ' part ' || (i % 7), 'stream_id', i, 'rating', CAST(i % 10 AS TEXT), 'extra', json_array(i % 3, NULL))) FROM n;`,
  `INSERT INTO xtream_cache VALUES ('series_list_2', ${blob(packedList.replace(/"stream_id"/g, '"series_id"'))}), ('vod_streams_2', ${blob(packedList)});`,
  "INSERT INTO catalog_changes (seq, tbl, key) VALUES (99999, 'title', 'movie_1');",
];

const one = (row: string) => [...BARE, row];
const movie = (v: Parameters<typeof title>[0]) => title({ id: q("movie_1"), type: q("movie"), ...v });
const list = (json: string) => `INSERT INTO xtream_cache VALUES ('vod_streams_1', ${q(json)});`;

interface Case {
  name: string;
  db: string;
  input: { copyColumns: { name: string; kind: Kind }[]; genres: { movie: string[]; series: string[] }; chunkBits?: number };
  fails?: boolean;
  node?: boolean;
  file?: string;
  sha1?: string;
  version?: number;
}

const databases: Record<string, string[]> = { odd, large, empty: BARE };
const cases: Case[] = [
  { name: "odd, small chunks", db: "odd", input: { copyColumns: BARE_COLUMNS, genres: ODD_GENRES, chunkBits: 9 } },
  { name: "odd", db: "odd", input: { copyColumns: BARE_COLUMNS, genres: ODD_GENRES } },
  { name: "odd, other categories and columns", db: "odd", input: { copyColumns: columns(["type", "id"], ["runtime", "tmdbId"], []), genres: { movie: ["18"], series: [] }, chunkBits: 8 } },
  { name: "empty", db: "empty", input: { copyColumns: BARE_COLUMNS, genres: { movie: [], series: [] } } },
  { name: "large", db: "large", input: { copyColumns: BARE_COLUMNS, genres: { movie: ["1", "2"], series: ["2"] }, chunkBits: 16 } },
];
const refuse = (name: string, sql: string[], node = false) => {
  databases[name] = sql;
  cases.push({ name, db: name, input: { copyColumns: BARE_COLUMNS, genres: { movie: ["1"], series: [] }, chunkBits: 9 }, fails: true, ...(node ? { node } : {}) });
};
refuse("bytes as a text", one(movie({ name: "X'4142'" })));
refuse("a text longer than a chunk", one(movie({ name: q("y".repeat(600)) })));
refuse("a packed list cut short", one(`INSERT INTO xtream_cache VALUES ('vod_streams_1', X'${zlib.deflateSync(Buffer.from("[1,2,3]")).subarray(0, 8).toString("hex")}');`));
refuse("an id with its own toString", one(list(`[{"stream_id":{"toString":1}}]`)));
refuse("no such table", ["CREATE TABLE content_meta (id, type);"]);
refuse("a date in free text", one(movie({ enrichedAt: q("Tue Oct 20 2026") })), true);
refuse("a number in hex", one(movie({ rating: q("0x10") })), true);
refuse("half a character in an id", one(list(String.raw`[{"stream_id":"\ud800"}]`)), true);
refuse("a number past JavaScript's", one(list(`[{"stream_id":1e999}]`)), true);

const run = (db: sqlite3.Database, sql: string) => new Promise<void>((resolve, reject) => db.exec(sql, (e) => (e ? reject(e) : resolve())));
const all = (db: sqlite3.Database, sql: string) => new Promise<any[]>((resolve, reject) => db.all(sql, (e, r) => (e ? reject(e) : resolve(r))));

/** The server's own database: its schema, change log and category lists of two profiles. */
async function server(): Promise<{ sql: string[]; profiles: { movie: string[]; series: string[] }[]; copyColumns: Case["input"]["copyColumns"] }> {
  const { initDB, sequelize } = await import("../../../src/db");
  const { loadSettings } = await import("../../../src/config/settings");
  const { setChangeCapture } = await import("../../../src/content/catalog/changes");
  const { COPY_COLUMNS } = await import("../../../src/content/catalog/store");
  const { readGenres, writeGenres } = await import("../../../src/infra/storage");
  await initDB();
  await loadSettings();
  await setChangeCapture(sequelize, true);
  const AT = "2026-12-20 10:00:00.000 +00:00";
  const insert = (table: string, row: Record<string, unknown>) =>
    sequelize.query(`INSERT INTO ${table} (${Object.keys(row).map((k) => `\`${k}\``).join(", ")}) VALUES (${Object.keys(row).map(() => "?").join(", ")})`, { replacements: Object.values(row) });
  const meta = (id: string, name: string, more: Record<string, unknown> = {}) =>
    insert("content_meta", { id, type: id.startsWith("series") ? "series" : "movie", name, trimmedName: name.toLowerCase(), source: "tmdb", isRepresentative: 1, createdAt: AT, updatedAt: AT, enrichedAt: AT, ...more });
  // Merged titles (one group, the words of the category and language in the name), a corrected match, My Library.
  await meta("movie_101", "Paper Lanterns (2021) - Hindi", { groupKey: "movie:9101", tmdbId: 9101, year: "2021", originalLanguage: "hi", poster: "/lantern.jpg", rating: 7.3, ratingCount: 120, cast: "Ana de Exemplo, Zoë O’Hara", portalCategoryId: "10", studios: "[\"Invented Films\"]", artLocked: "{\"poster\":true}", imdbRating: 6.9, runtime: 101 });
  await meta("movie_102", "Paper Lanterns 4K", { groupKey: "movie:9101", tmdbId: 9101, year: "2021", originalLanguage: "hi", poster: "/lantern.jpg", rating: 7.3, isRepresentative: 0, portalCategoryId: "11" });
  await meta("movie_103", "UK | The Quiet Harbour", { groupKey: "movie:the quiet harbour", year: null, source: "none", enrichedAt: null, portalCategoryId: "12" });
  await meta("series_7", "Salt & Iron", { groupKey: "series:77", tmdbId: 77, portalCategoryId: "20", overview: "A town, a mine, two families." });
  await meta("movie_1000101", "Other Provider's Film", { groupKey: "movie:9102", tmdbId: 9102, portalCategoryId: "1000010" });
  await meta("movie_local_1", "Home Video", { groupKey: "movie:local 1", source: "local", poster: "/api/local/1/poster" });
  for (const [table, id, value] of [["content_genres", "movie_101", "Drama"], ["content_genres", "movie_102", "Drama"], ["content_genres", "series_7", "Crime"], ["content_countries", "movie_101", "IN"], ["content_themes", "series_7", "small town"]]) {
    await insert(table, { contentId: id, value, isRepresentative: 1 });
  }
  await insert("people", { id: 1, tmdbPersonId: 501, name: "Ana de Exemplo", photo: "/ana.jpg", biography: "Born in a port town.", knownFor: "Acting", detailsCheckedAt: AT });
  await insert("people", { id: 2, tmdbPersonId: 502, name: "Zoë O’Hara" });
  for (const [titleKey, personId, kind, role, sortOrder] of [["movie:9101", 1, "cast", "Mira", 0], ["movie:9101", 2, "cast", "The \"Captain\"", 1], ["movie:9101", 2, "director", null, 0], ["series:77", 1, "creator", null, 0]]) {
    await insert("title_people", { titleKey, personId, kind, role, sortOrder });
  }
  const film = (id: number, name: string, category_id: string) => ({ num: id, name, stream_type: "movie", stream_id: id, stream_icon: `http://portal.invalid/${id}.jpg`, rating: "7.1", added: "1700000000", category_id });
  const lists: Record<string, unknown[]> = {
    vod_streams_10: [film(101, "Paper Lanterns (2021) - Hindi", "10")],
    vod_streams_11: [film(102, "Paper Lanterns 4K", "11"), film(101, "Paper Lanterns (2021) - Hindi", "11")],
    vod_streams_12: [film(103, "UK | The Quiet Harbour", "12"), film(104, "Not yet stored", "12")],
    series_list_20: [{ num: 1, name: "Salt & Iron", series_id: 7, cover: "", plot: "A town, a mine, two families.", genre: "Crime" }],
    vod_streams_1000010: [film(1000101, "Other Provider's Film", "1000010")],
  };
  for (const [key, value] of Object.entries(lists)) await sequelize.query(`INSERT INTO xtream_cache (key, value, expiresAt) VALUES (?, ${key.endsWith("11") ? q(JSON.stringify(value)) : blob(JSON.stringify(value))}, ?)`, { replacements: [key, AT] });
  // Two profiles; "*" is the "All" entry the server leaves out; 12 is hidden (the build keeps it: hiding is done when read).
  const genre = (id: string, name: string) => ({ id, title: name, name, alias: name.toLowerCase(), censored: 0 });
  for (const [name, active] of [["First", 1], ["Second", 0]] as const) await sequelize.query("INSERT INTO config_profiles (name, isActive, createdAt, updatedAt, config) VALUES (?, ?, ?, ?, '{}')", { replacements: [name, active, AT, AT] });
  await writeGenres([genre("*", "All"), genre("10", "Hindi films"), genre("12", "Hidden"), genre("11", "4K")], "movie", 1);
  await writeGenres([genre("*", "All"), genre("20", "Shows")], "series", 1);
  await writeGenres([genre("1000010", "Other films")], "movie", 2);
  await insert("genre_overrides", { genre_key: "movie:12", hidden: 1, createdAt: AT, updatedAt: AT });
  await sequelize.query("UPDATE content_meta SET rating = 7.4 WHERE id = 'movie_102'");
  const ids = async (type: "movie" | "series", profile: number) => (await readGenres(type, profile)).map((g: any) => String(g.id)).filter((id: string) => id && id !== "*");
  const profiles = [];
  for (const p of [1, 2]) profiles.push({ movie: await ids("movie", p), series: await ids("series", p) });

  // What the build reads, as SQL.
  const db = new sqlite3.Database(path.join(temp, "database.db"), sqlite3.OPEN_READONLY);
  const sql: string[] = [];
  for (const t of ["content_meta", "content_genres", "content_countries", "content_themes", "people", "title_people", "xtream_cache", "catalog_changes"]) {
    sql.push(`${(await all(db, `SELECT sql FROM sqlite_master WHERE type = 'table' AND name = '${t}'`))[0].sql};`);
    const cols = (await all(db, `PRAGMA table_info(${t})`)).map((c) => `\`${c.name}\``);
    // `at` is the time of the run.
    for (const r of await all(db, `SELECT ${["rowid", ...cols].map((c) => (c === "`at`" ? "'0'" : `quote(${c})`)).join(" || ', ' || ")} AS v FROM ${t} ORDER BY rowid`)) sql.push(`INSERT INTO ${t} (rowid, ${cols.join(", ")}) VALUES (${r.v});`);
  }
  db.close();
  return { sql, profiles, copyColumns: COPY_COLUMNS };
}

async function main() {
  const { buildSnapshot } = await import("../../../src/content/catalog/builder");
  const { writeSnapshotFile } = await import("../../../src/content/catalog/format");
  const { COLUMNS, makeDb } = await import("../../../test/fixtures/catalogDb");
  const own = await server();
  databases.server = own.sql;
  own.profiles.forEach((genres, i) => cases.push({ name: `server, profile ${i + 1}`, db: "server", input: { copyColumns: own.copyColumns, genres, ...(i ? { chunkBits: 10 } : {}) } }));
  // The database of test/catalog.test.ts.
  const fixture = new sqlite3.Database(await makeDb(), sqlite3.OPEN_READONLY);
  databases.fixture = [];
  for (const t of await all(fixture, "SELECT name, sql FROM sqlite_master WHERE type = 'table' AND name NOT LIKE 'sqlite_%'")) {
    databases.fixture.push(`${t.sql};`);
    const cols = (await all(fixture, `PRAGMA table_info(${t.name})`)).map((c) => `\`${c.name}\``);
    for (const r of await all(fixture, `SELECT ${["rowid", ...cols].map((c) => `quote(${c})`).join(" || ', ' || ")} AS v FROM ${t.name} ORDER BY rowid`)) databases.fixture.push(`INSERT INTO ${t.name} (rowid, ${cols.join(", ")}) VALUES (${r.v});`);
  }
  fixture.close();
  cases.push({ name: "fixture", db: "fixture", input: { copyColumns: COLUMNS, genres: { movie: ["10", "11"], series: ["20"] }, chunkBits: 7 } });

  const dir = path.join(here, "catalog-build");
  fs.rmSync(dir, { recursive: true, force: true });
  fs.mkdirSync(dir, { recursive: true });
  for (const [n, c] of cases.entries()) {
    const dbPath = path.join(temp, `case-${n}.db`);
    const db = new sqlite3.Database(dbPath);
    await run(db, databases[c.db].join("\n"));
    await new Promise<void>((resolve) => db.close(() => resolve()));
    let out: Awaited<ReturnType<typeof buildSnapshot>>;
    try {
      out = await buildSnapshot({ dbPath, ...c.input });
    } catch (e: any) {
      if (!c.fails || c.node) throw new Error(`${c.name}: ${e.message}`);
      console.log(`${c.name}: fails in Node (${e.message})`);
      continue;
    }
    if (c.fails) {
      if (!c.node) throw new Error(`${c.name}: Node built it`);
      continue;
    }
    const written = await writeSnapshotFile(path.join(temp, `out-${n}`), { version: out.version, builtAt: BUILT_AT, checksum: out.checksum, counts: out.counts }, out.sections);
    const bytes = fs.readFileSync(written);
    c.version = out.version;
    if (bytes.length > 200_000) c.sha1 = crypto.createHash("sha1").update(bytes).digest("hex");
    else {
      c.file = `${c.name.replace(/[^a-z0-9]+/g, "-")}.bin`;
      fs.writeFileSync(path.join(dir, c.file), bytes);
    }
    console.log(`${c.name}: ${bytes.length} bytes, ${JSON.stringify(out.counts)}`);
  }
  const file = path.join(here, "catalog-build.json");
  fs.writeFileSync(file, `${JSON.stringify({ builtAt: BUILT_AT, databases, cases }, null, 1)}\n`);
  console.log(`${cases.length} cases, ${fs.statSync(file).size} bytes`);
}

main().then(() => process.exit(0), (e) => { console.error(e); process.exit(1); });
