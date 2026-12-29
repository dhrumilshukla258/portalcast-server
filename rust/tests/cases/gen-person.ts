// Writes rust/tests/cases/person.json: what GET /api/v2/people/{id} needs besides the cards,
// from Node's own functions (src/content/people.ts personDetails and personCredits, then the
// ordering and photo handling of personPage in src/routes/discover/index.ts, which is not
// exported: its expressions are repeated here). fetchPerson is a stub: a case that makes Node ask
// TMDB must say so (`fetches`), and Rust leaves it to Node. The "collation" part records
// String.prototype.localeCompare for printable ASCII (the order of single characters and the sign
// of random pairs), from which rust/crates/discover/src/person.rs derives its comparison.
// Run: node scripts/in-temp.mjs rust/tests/cases/gen-person.ts
import fs from "fs";
import os from "os";
import path from "path";

const SECRET = "test-secret-for-the-route-parity-cases-only-9876543210";
process.env.JWT_SECRET = SECRET;
process.env.SQLITE_DB_PATH = fs.mkdtempSync(path.join(os.tmpdir(), "pc-gen-person-"));
const here = path.dirname(new URL(import.meta.url).pathname.replace(/^\/([A-Za-z]:)/, "$1"));

const AT = "2026-12-22 10:00:00.000 +00:00";
const TABLES = ["content_meta", "people", "title_people"];
const ORIGIN = "http://tv.example.invalid:3000";

// ---- collation ----------------------------------------------------------------------------
function collation() {
  const all: string[] = [];
  for (let c = 0x20; c <= 0x7e; c++) all.push(String.fromCharCode(c));
  const sorted = [...all].sort((a, b) => a.localeCompare(b));
  // Primary order: one character per group of characters that differ only in case.
  const base = (a: string, b: string) => a.localeCompare(b, undefined, { sensitivity: "base" }) === 0;
  const order: string[] = [];
  for (const c of sorted) if (!order.some((o) => base(o, c))) order.push(c.toLowerCase());
  for (const c of sorted) if (!order.includes(c.toLowerCase())) throw new Error(`character ${c} lost`);
  for (const l of "abcdefghijklmnopqrstuvwxyz") if (!(l.localeCompare(l.toUpperCase()) < 0)) throw new Error("lowercase is not first");
  let seed = 12345;
  const rnd = () => {
    seed = (seed + 0x6d2b79f5) | 0;
    let t = Math.imul(seed ^ (seed >>> 15), 1 | seed);
    t = (t + Math.imul(t ^ (t >>> 7), 61 | t)) ^ t;
    return ((t ^ (t >>> 14)) >>> 0) / 4294967296;
  };
  const make = (alphabet: string, max: number) => {
    const n = 1 + Math.floor(rnd() * max);
    let s = "";
    for (let i = 0; i < n; i++) s += alphabet[Math.floor(rnd() * alphabet.length)];
    return s;
  };
  const pairs: [string, string, number][] = [];
  for (let i = 0; i < 1500; i++) pairs.push([make(all.join(""), 6), make(all.join(""), 6), 0]);
  for (let i = 0; i < 1500; i++) pairs.push([make("aAbB01 -_.", 5), make("aAbB01 -_.", 5), 0]);
  for (const p of pairs) p[2] = Math.sign(p[0].localeCompare(p[1]));
  if (!pairs.some((p) => p[2] === 0) || !pairs.some((p) => p[2] > 0) || !pairs.some((p) => p[2] < 0)) throw new Error("pairs lack a sign");
  return { order: order.join(""), pairs };
}

async function main() {
  const { initDB, sequelize } = await import("../../../src/db");
  await initDB();
  const { loadSettings, saveSetting } = await import("../../../src/config/settings");
  await loadSettings();
  await saveSetting("catalogSnapshot", false);
  await saveSetting("imageCacheGb", 200);
  const { personDetails, personCredits } = await import("../../../src/content/people");
  const { proxiedImageUrl } = await import("../../../src/providers/portalAssets");

  const run = (sql: string, replacements: unknown[] = []) => sequelize.query(sql, { replacements });
  const rows = async (sql: string) => (await sequelize.query(sql))[0] as Record<string, unknown>[];
  const meta = (m: Record<string, unknown>) => {
    const cols = Object.keys(m);
    return run(`INSERT INTO content_meta (${cols.map((c) => `\`${c}\``).join(", ")}, createdAt, updatedAt) VALUES (${cols.map(() => "?").join(", ")}, ?, ?)`, [...Object.values(m), AT, AT]);
  };
  const person = (id: number, name: string, photo: string | null, tmdb: number | null, extra: Record<string, unknown> = {}) => {
    const cols = ["id", "tmdbPersonId", "name", "photo", ...Object.keys(extra)];
    return run(`INSERT INTO people (${cols.join(", ")}) VALUES (${cols.map(() => "?").join(", ")})`, [id, tmdb, name, photo, ...Object.values(extra)]);
  };
  const credit = (titleKey: string, personId: number, kind: string, role: string | null, sortOrder: number) =>
    run("INSERT INTO title_people (titleKey, personId, kind, role, sortOrder) VALUES (?, ?, ?, ?, ?)", [titleKey, personId, kind, role, sortOrder]);

  const fresh = new Date().toISOString();
  const old = new Date(Date.now() - 60 * 86_400_000).toISOString();
  const recent = new Date(Date.now() - 5 * 86_400_000).toISOString();
  const seqFresh = new Date().toISOString().replace("T", " ").replace("Z", " +00:00");
  const FULL = { biography: "Born \"here\"\nand there", knownFor: "Acting", birthday: "1970-01-02", deathday: "2020-03-04", placeOfBirth: "Zürich, Switzerland" };

  // ---- people ----
  await person(1, "Ann Actor", "/ann1234.jpg", 11, { ...FULL, detailsCheckedAt: fresh, gender: 1 });
  await person(2, "Bob Many", "https://portal.invalid/bob.png", 12, { detailsCheckedAt: recent });
  await person(3, "Cy Writer", "", 13, { detailsCheckedAt: seqFresh, biography: null });
  await person(4, "Dee Nobody", null, 14, { ...FULL, detailsCheckedAt: fresh });
  await person(5, "Eve Ties", "https://image.tmdb.org/t/p/w500/eve.jpg", null);
  await person(6, "Fay Accent", "local-art:x", null);
  await person(7, "Gus Lateaccent", null, null);
  await person(8, "Hal Stale", "/hal.jpg", 18, { detailsCheckedAt: old });
  await person(9, "Ivy Unchecked", null, 19);
  await person(10, "Jo Zero", "/jo.jpg", 0);
  await person(11, "Kim BadDate", null, 21, { detailsCheckedAt: "yesterday" });
  await person(12, "Lee NoTmdbOld", "/lee.jpg", null, { detailsCheckedAt: "garbage", biography: "Bio" });
  await person(13, "Max BadYear", null, null);
  await person(14, "Nia Votes", null, null);

  // ---- titles ----
  const T = (id: string, extra: Record<string, unknown>) => meta({ id, type: "movie", ...extra });
  // person 1
  await T("movie_1", { tmdbId: 100, groupKey: "movie:g1", isRepresentative: 0, year: "2020", name: "One", imdbVotes: 10, ratingCount: 5 });
  await T("movie_2", { tmdbId: 100, groupKey: "movie:g1", isRepresentative: 1, year: "2020", name: "One HD", imdbVotes: 1000, ratingCount: 50 });
  await T("movie_3", { tmdbId: 300, groupKey: "movie:g3", isRepresentative: 0, year: "2019", name: "Three", imdbVotes: null, ratingCount: 7 });
  await T("movie_3b", { groupKey: "movie:g3", isRepresentative: 1, year: "2018", name: "Three Rep", imdbVotes: 300, ratingCount: null });
  await T("movie_4", { tmdbId: 400, groupKey: "movie:g4", isRepresentative: 0, year: "2017", name: "Four", imdbVotes: 5, ratingCount: 4000 });
  await T("movie_4b", { tmdbId: 400, groupKey: "movie:g4", isRepresentative: 0, year: "2016", name: "Four copy" });
  await T("movie_5", { tmdbId: 500, isRepresentative: 1, year: "2015", name: "Five", imdbVotes: 0, ratingCount: 0 });
  await T("movie_6", { tmdbId: 600, groupKey: "", isRepresentative: null, year: "", name: "Six no year", imdbVotes: 20 });
  await T("movie_7", { tmdbId: 700, groupKey: "movie:g7", isRepresentative: 0, year: "2012", name: "Seven", imdbVotes: 1 });
  await T("movie_7b", { tmdbId: 701, groupKey: "movie:g7", isRepresentative: 1, year: "2012", name: "Seven B", imdbVotes: 2 });
  await T("movie_local1", { year: "2020", name: "Local one", isRepresentative: 1 });
  await T("movie_local2", { year: null, name: null, isRepresentative: 0 });
  await T("series_8", { type: "series", tmdbId: 800, groupKey: "series:g8", isRepresentative: 1, year: "2021", name: "Series Eight", imdbVotes: 99999, ratingCount: 3 });
  await T("movie_8", { tmdbId: 800, groupKey: "movie:g8m", isRepresentative: 1, year: "2021", name: "Movie Eight", imdbVotes: 100, ratingCount: 100000 });
  await T("movie_9", { tmdbId: 900, groupKey: "movie:g9", isRepresentative: 1, year: "2010", name: "Hidden nine", imdbVotes: 1 });
  await T("movie_10", { tmdbId: 1000, groupKey: "movie:g10", isRepresentative: 1, year: "2010", name: "Ten", imdbVotes: 3 });
  await T("movie_11", { tmdbId: 1100, isRepresentative: 1, year: "2008", name: "Writer only", imdbVotes: 3 });
  await T("movie_12", { tmdbId: 1200, isRepresentative: 1, year: "2008", name: "Billing two", imdbVotes: 4 });
  await T("movie_13", { tmdbId: 1300, isRepresentative: 1, year: "2008", name: "Billing three", imdbVotes: 5 });
  await T("movie_14", { tmdbId: 1400, isRepresentative: 1, year: "2008", name: "Creator", imdbVotes: 2 });
  await T("movie_15", { tmdbId: 1500, isRepresentative: 1, year: "2008", name: "Director only", imdbVotes: 6, ratingCount: 6 });
  await credit("movie:100", 1, "cast", "Lead", 0);
  await credit("movie:100", 1, "director", null, 0);
  await credit("movie:100", 1, "cast", "Voice", 7);
  await credit("movie:300", 1, "cast", null, 5);
  await credit("movie:400", 1, "cast", "Four", 3);
  await credit("movie:500", 1, "writer", "Story", 0);
  await credit("movie_5", 1, "cast", "Own list", 0);
  await credit("movie:600", 1, "cast", "Six", 1);
  await credit("movie:0600", 1, "cast", "Six again", 1);
  await credit("movie:700", 1, "cast", "Seven", 0);
  await credit("movie:701", 1, "cast", "Seven too", 4);
  await credit("movie:701", 1, "writer", "Seven too", 4);
  await credit("movie_local1", 1, "cast", "Local", 0);
  await credit("movie_local2", 1, "cast", "Local", 0);
  await credit("movie_nowhere", 1, "cast", "Not in catalog", 0);
  await credit("movie:99999", 1, "cast", "Not in catalog", 0);
  await credit("series:800", 1, "creator", "Creator", 0);
  await credit("movie:800", 1, "cast", "Eight", 10);
  await credit("movie:900", 1, "cast", "Hidden", 0);
  await credit("movie:1000", 1, "cast", "Ten", 2);
  await credit("movie:1100", 1, "writer", "Wrote", 0);
  await credit("movie:1200", 1, "cast", "Two", 2);
  await credit("movie:1300", 1, "cast", "Three", 3);
  await credit("movie:1400", 1, "creator", null, 9);
  await credit("movie:1500", 1, "director", null, 9);
  // person 2: more than 200 titles
  for (let i = 0; i < 450; i++) {
    const tmdb = 2000 + i;
    await T(`movie_m${i}`, { tmdbId: tmdb, groupKey: i % 3 === 0 ? `movie:gm${i}` : null, isRepresentative: i % 5 === 0 ? 0 : 1, year: String(1980 + (i * 7) % 45), name: `Many ${(i * 37) % 450}`, imdbVotes: (i * 13) % 977, ratingCount: (i * 29) % 811 });
    if (i % 5 === 0 && i % 3 === 0) await T(`movie_m${i}r`, { groupKey: `movie:gm${i}`, isRepresentative: 1, year: String(1981 + (i % 40)), name: `Many rep ${i}`, imdbVotes: i });
    await credit(`movie:${tmdb}`, 2, i % 4 === 0 ? "director" : "cast", i % 2 ? `Role ${i}` : null, i % 6);
  }
  // person 3: writers only
  await credit("movie:1100", 3, "writer", "Wrote", 0);
  await credit("movie:1200", 3, "writer", null, 0);
  await credit("movie:1200", 3, "writer", "Also", 1);
  // person 5: name ties in one year
  const tieNames: (string | null)[] = ["Alpha", "alpha", "ALPHA", "aLpHa", "Alpha 1", "Alpha1", "Alpha-1", "Alpha_1", "Alpha.1", "alpha 10", "Alpha 2",
    "Alpha  2", "a", "A", "b", "B", "1", "10", "2", "", " ", "null", "Null", null, "~tilde", "!bang", "#hash", "Zed", "zed ", "zed", "$", "a b", "ab", "a-b", "a_b", "A.B", "[x]", "{x}", "(x)", "x&y", "x+y", "x=y", "x<y", "x@y", "x\\y", "x/y", "x'y", "x\"y", "x`y", "x^y", "x|y", "x%y", "x*y", "x?y", "x:y", "x;y", "x,y", "x!y"];
  for (let i = 0; i < tieNames.length; i++) {
    await T(`movie_t${i}`, { tmdbId: 5000 + i, isRepresentative: 1, year: "2001", name: tieNames[i], imdbVotes: i });
    await credit(`movie:${5000 + i}`, 5, "cast", null, i);
  }
  await T("movie_t_y1", { tmdbId: 5900, isRepresentative: 1, year: "2002", name: "Alpha", imdbVotes: 1 });
  await credit("movie:5900", 5, "cast", null, 0);
  // person 6: a non-ASCII name tied by year; person 7: non-ASCII names in different years
  await T("movie_a1", { tmdbId: 6001, isRepresentative: 1, year: "2005", name: "Café" });
  await T("movie_a2", { tmdbId: 6002, isRepresentative: 1, year: "2005", name: "Cafe" });
  await credit("movie:6001", 6, "cast", null, 0);
  await credit("movie:6002", 6, "cast", null, 0);
  await T("movie_b1", { tmdbId: 7001, isRepresentative: 1, year: "2005", name: "Éclair" });
  await T("movie_b2", { tmdbId: 7002, isRepresentative: 1, year: "2006", name: "Zoo" });
  await T("movie_b3", { tmdbId: 7003, isRepresentative: 1, year: "2006", name: "Zoo 2" });
  await credit("movie:7001", 7, "cast", null, 0);
  await credit("movie:7002", 7, "cast", null, 0);
  await credit("movie:7003", 7, "cast", null, 0);
  // people with a TMDB id whose details are old, never checked or unreadable (Node asks TMDB)
  for (const p of [8, 9, 11]) await credit("movie:1000", p, "cast", "X", 0);
  await credit("movie:1000", 10, "cast", "Zero", 0);
  await credit("movie:1000", 12, "cast", "Y", 0);
  // person 13: a year Rust cannot read as JavaScript does; person 14: votes
  await T("movie_y1", { tmdbId: 8001, isRepresentative: 1, year: "20x1", name: "Odd year" });
  await T("movie_y2", { tmdbId: 8002, isRepresentative: 1, year: "2001", name: "Normal" });
  await credit("movie:8001", 13, "cast", null, 0);
  await credit("movie:8002", 13, "cast", null, 0);
  for (let i = 0; i < 6; i++) {
    await T(`movie_v${i}`, { tmdbId: 9000 + i, isRepresentative: 1, year: "2000", name: `Votes ${i}`, imdbVotes: [null, 0, 50, 5, 500, 500][i], ratingCount: [null, 70, 20, 5000, 400, 900][i] });
    await credit(`movie:${9000 + i}`, 14, "cast", null, [5, 5, 5, 5, 0, 5][i]);
  }

  const tables: Record<string, unknown> = {};
  // Columns that are NULL are left out of the dump (they load as NULL again), to keep the file small.
  for (const t of TABLES) tables[t] = (await rows(`SELECT * FROM \`${t}\` ORDER BY rowid`)).map((r) => Object.fromEntries(Object.entries(r).filter(([, v]) => v !== null)));

  interface Ask { name: string; id: number; hidden?: string[]; fetches?: boolean; rustNone?: boolean }
  const ASKS: Ask[] = [
    { name: "many titles, groups, roles, billing", id: 1 },
    { name: "the same with hidden titles", id: 1, hidden: ["movie_9", "movie_2", "movie_local1", "series_8"] },
    { name: "more than 200 titles", id: 2 },
    { name: "writers only", id: 3 },
    { name: "details with no credits", id: 4 },
    { name: "name ties in one year", id: 5 },
    { name: "a name that is not ASCII ties in a year", id: 6, rustNone: true },
    { name: "non-ASCII names in years of their own", id: 7 },
    { name: "details asked from TMDB: stale", id: 8, fetches: true, rustNone: true },
    { name: "details asked from TMDB: never checked", id: 9, fetches: true, rustNone: true },
    { name: "tmdbPersonId 0 never asks", id: 10 },
    { name: "unreadable check time with a TMDB id", id: 11, fetches: true, rustNone: true },
    { name: "check time with no TMDB id is not read", id: 12 },
    { name: "a year that is not plain digits", id: 13, rustNone: true },
    { name: "votes", id: 14 },
    { name: "unknown id", id: 999 },
  ];

  const cases = [];
  for (const a of ASKS) {
    let asked = false;
    const fetchPerson = async () => { asked = true; return null; };
    const now = Date.now();
    const d = await personDetails(a.id, fetchPerson);
    if (asked !== !!a.fetches) throw new Error(`${a.name}: fetch ${asked}`);
    if (!d) {
      cases.push({ name: a.name, id: a.id, hidden: [], now, fetches: false, rustNone: false, found: false });
      continue;
    }
    const hidden = new Set(a.hidden ?? []);
    const credits = (await personCredits(a.id)).filter((c) => !hidden.has(c.row.id));
    const votes = (r: any) => Math.max(Number(r.imdbVotes) || 0, Number(r.ratingCount) || 0);
    const order = credits.map((c, i) => ({ i, lead: c.lead ? 1 : 0, v: votes(c.row) })).sort((x, y) => y.lead - x.lead || y.v - x.v);
    const shown = { ...d, photo: d.photo ? proxiedImageUrl(d.photo, ORIGIN) : null };
    cases.push({
      name: a.name, id: a.id, hidden: [...hidden], now, fetches: !!a.fetches, rustNone: !!a.rustNone, found: true,
      details: JSON.stringify(shown),
      credits: credits.map((c) => ({ id: c.row.id, roles: JSON.stringify(c.roles), lead: c.lead })),
      knownFor: order.map((o) => o.i),
    });
  }
  const answered = cases.filter((c) => !c.rustNone).length;
  if (!cases.some((c) => c.found === false)) throw new Error("no unknown id");
  const out = { secret: SECRET, origin: ORIGIN, imageCacheGb: 200, tables, collation: collation(), cases };
  const file = path.join(here, "person.json");
  fs.writeFileSync(file, JSON.stringify(out) + "\n");
  console.log(`person.json: ${cases.length} cases (${answered} Rust answers), ${fs.statSync(file).size} bytes`);
}

main().then(() => process.exit(0), (e) => { console.error(e); process.exit(1); });
