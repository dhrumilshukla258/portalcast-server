// Writes rust/tests/cases/people-jobs.json: what Node's people jobs leave in the database and what they ask TMDB
// (content/people.ts tidyPeople, mergeNameOnlyPeople, personDetails; content/peopleGender.ts fillPeopleGenders and
// people.ts titlesNeedingGender, storeTitleGenders; content/tags.ts removeOrphanTags; content/tmdb.ts fetchPerson,
// fetchCreditGenders). Each scenario is a small database of invented people and titles and a list of steps; per
// step the questions with their answers (and when, counted from the step's start) and the rows that changed.
// rust/crates/titles/src/people_jobs.rs takes the same steps: it may ask nothing else, and must leave the same rows.
// Nothing leaves this process: the network is closed before anything of src/ is loaded, TMDB is a table in
// this file, and time passes only in the pauses of src/content.
// Run: node scripts/in-temp.mjs rust/tests/cases/gen-people-jobs.ts
import "./provider-stand-in"; // first: from here on no connection leaves this machine
import axios from "axios"; // the instance src/ uses
import fs from "fs";
import http from "http";
import https from "https";
import os from "os";
import path from "path";

// ── the network is shut, whatever asks ──────────────────────────────────────────────────────
const shut = (what: string) => (..._args: any[]) => { throw new Error(`a generator tried to reach the network (${what})`); };
for (const m of [http, https] as any[]) for (const f of ["request", "get"]) m[f] = shut(`${m === http ? "http" : "https"}.${f}`);
(globalThis as any).fetch = shut("fetch");
for (const m of ["post", "put", "patch", "delete", "head", "options", "request"]) (axios as any)[m] = shut(`axios.${m}`);

const folder = fs.mkdtempSync(path.join(os.tmpdir(), "pc-gen-people-jobs-"));
process.env.JWT_SECRET = "test-secret-for-the-people-jobs-cases-only-9876543210";
process.env.SQLITE_DB_PATH = folder;
delete process.env.TMDB_API_READ_TOKEN;
const here = path.dirname(new URL(import.meta.url).pathname.replace(/^\/([A-Za-z]:)/, "$1"));

// ── time ────────────────────────────────────────────────────────────────────────────────────
const RealDate = Date;
const START = RealDate.UTC(2026, 11, 22, 10, 0, 0, 0);
let clock = START;
class StoodDate extends RealDate {
  constructor(...args: any[]) {
    if (args.length) super(...(args as [any]));
    else super(clock);
  }
  static now() { return clock; }
}
globalThis.Date = StoodDate as DateConstructor;
// A pause in src/content passes at once and moves the clock; everyone else's timers are real.
const realTimeout = globalThis.setTimeout;
(globalThis as any).setTimeout = (run: any, ms = 0, ...args: any[]) => {
  const caller = String(new Error().stack).split("\n")[2] ?? "";
  if (/src[\\/]content[\\/]/.test(caller)) { clock += ms; return setImmediate(run, ...args); }
  return realTimeout(run, ms, ...args);
};

// ── what is outside: TMDB, as a table ───────────────────────────────────────────────────────
type Row = Record<string, any>;
/** {json}, {status} or {away: true}. */
type Reply = { json?: any; status?: number; away?: boolean };
type World = Record<string, Reply>;
const ok = (json: any): Reply => ({ json });
const AWAY: Reply = { away: true };
const MISSING: Reply = { status: 404 };
const BROKEN: Reply = { status: 500 };

let world: World = {};
let begun = clock;
let asks: Row[] = [];
let unplanned: string[] = [];
async function outside(url: string): Promise<any> {
  const base = "https://api.themoviedb.org/3";
  if (!url.startsWith(base)) throw new Error(`asked outside: ${url}`);
  const ask = url.slice(base.length);
  let got = world[ask];
  if (!got) { unplanned.push(ask); got = BROKEN; }
  asks.push({ at: clock - begun, ask, ...got });
  if (got.away) throw Object.assign(new Error("socket hang up"), { code: "ECONNRESET" });
  if (got.status) throw Object.assign(new Error(`status ${got.status}`), { response: { status: got.status } });
  return { data: structuredClone(got.json) };
}

// ── scenarios ───────────────────────────────────────────────────────────────────────────────
interface Step { do: string; [key: string]: any; world?: World }
interface Scenario { name: string; tables: Record<string, Row[]>; steps: Step[] }
const AT = "2026-12-01 08:00:00.000 +00:00";
const DAY = 86_400_000;
const stored = (ms: number) => new RealDate(ms).toISOString().replace("T", " ").replace("Z", " +00:00");
const title = (id: string, tmdbId: number | null, extra: Row = {}): Row => ({
  id, type: id.startsWith("series") ? "series" : "movie", name: id, source: "tmdb", ...(tmdbId ? { tmdbId } : {}), createdAt: AT, updatedAt: AT, ...extra,
});
const person = (id: number, tmdbPersonId: number | null, name: string, extra: Row = {}): Row => ({ id, ...(tmdbPersonId ? { tmdbPersonId } : {}), name, ...extra });
const credit = (titleKey: string, personId: number, kind = "cast", role: string | null = null, sortOrder = 0): Row => ({ titleKey, personId, kind, ...(role !== null ? { role } : {}), sortOrder });
const tag = (id: number, contentId: string, value: string, isRepresentative = 1): Row => ({ id, contentId, value, isRepresentative });

// Twenty titles: movies 1-14 (TMDB 901-914), series 15-20 (TMDB 915-920). A tenth of them is two.
const TWENTY = [...Array.from({ length: 14 }, (_, i) => title(`movie_${i + 1}`, 901 + i)), ...Array.from({ length: 6 }, (_, i) => title(`series_${i + 15}`, 915 + i))];

const GENDERS_WORLD_1: World = {
  // Five unknown people, one known (2), one "none" (0); TMDB names people that are not here and some it says nothing about.
  "/movie/900/credits": ok({
    cast: [
      { id: 1012, gender: 1 }, { id: 1013, gender: 2 }, { id: 1014, gender: 0 }, { id: 1004, gender: 1 }, { id: 1005, gender: 3 }, { id: 1099, gender: 2 },
    ],
    crew: [{ id: 1014, gender: 3 }, { id: 1015, gender: 2 }, { id: 1015, gender: 0 }, { id: 1016 }, { id: 1077, gender: 7 }, { id: 1078, gender: null }],
  }),
  "/tv/901/aggregate_credits": ok({ cast: [{ id: 1017, gender: 2 }, { id: 1018, gender: 0 }], crew: [] }),
  "/tv/901?language=en-US": ok({ created_by: [{ id: 1018, gender: 1 }, { id: 1019, gender: 2 }, { id: 1017, gender: 1 }] }),
  "/movie/902/credits": MISSING,
  "/movie/903/credits": ok({}),
  "/movie/904/credits": BROKEN,
};
const GENDERS_WORLD_2: World = {
  "/movie/902/credits": ok({ cast: [{ id: 1021, gender: 1 }, { id: 1022, gender: 2 }], crew: [] }),
  "/movie/903/credits": ok({ cast: [], crew: [{ id: 1024, gender: 2 }] }),
  "/movie/904/credits": ok({ cast: [{ id: 1026, gender: 1 }] }),
};

const unknown = (ids: number[]) => ids.map((i) => person(i, 1000 + i, `Person ${i}`));
const lists = (key: string, ids: number[]) => ids.map((i) => credit(key, i, "cast", null, i));
const range = (from: number, to: number) => Array.from({ length: to - from + 1 }, (_, i) => from + i);

const SCENARIOS: Scenario[] = [
  {
    name: "lists of titles that are gone, persons in no list",
    tables: {
      content_meta: [...TWENTY, title("movie_L1", null)],
      people: [
        person(1, 11, "Ann Actor"), person(2, 12, "Ben Player"), person(3, 13, "Cat Cast"), person(4, 14, "Dee Rector"), person(5, null, "Eve Only"),
        person(6, 16, "Fay Writer"), person(7, 17, "Gus Local"), person(8, 18, "Hal Maker"),
      ],
      title_people: [
        credit("movie:901", 1, "cast", "Lead"), credit("movie:901", 2, "cast", "Friend", 1), credit("series:915", 2), credit("series:915", 3, "director"),
        credit("movie_L1", 7), credit("movie:777", 3), credit("series:901", 6, "writer", "Story"), credit("movie_99", 1, "cast", "x"), credit("series:920", 8, "creator"),
      ],
    },
    steps: [
      { do: "tidy" },
      { do: "tidy" },
      { do: "sql", sql: "DELETE FROM content_meta WHERE id = 'series_20'" },
      { do: "tidy" },
      { do: "sql", sql: "DELETE FROM content_meta WHERE id = 'movie_L1'" },
      { do: "tidy" },
    ],
  },
  {
    name: "name-only persons folded into a TMDB person",
    tables: {
      people: [
        person(1, 11, "Ann Actor"), person(2, 12, "Sam Twin"), person(3, 13, "Sam Twin"), person(4, 14, "Cher"), person(5, 15, "Dee Rector"),
        person(10, null, "Ann Actor"), person(11, null, "Ann Actor"), person(12, null, "Sam Twin"), person(13, null, "Cher"), person(14, null, "Ann  Actor"),
        person(15, null, "Lone Name"), person(16, null, "ann actor"), person(17, null, "Dee Rector"), person(18, null, " Dee Rector"),
      ],
      title_people: [
        credit("movie:901", 1, "cast", "Lead"), credit("movie:901", 10, "cast", "Lead", 1), credit("movie:901", 10, "director", null, 2),
        credit("movie:902", 10, "cast", "Cameo"), credit("movie:902", 11, "cast", "Cameo", 1),
        credit("movie:903", 12), credit("movie:903", 13, "cast", null, 1), credit("movie:903", 14, "cast", null, 2), credit("movie:903", 15, "cast", null, 3),
        credit("movie:903", 16, "cast", null, 4), credit("movie:903", 17, "writer", "Story", 5), credit("movie:903", 18, "cast", null, 6), credit("movie:903", 5, "cast", null, 7),
      ],
    },
    steps: [{ do: "merge" }, { do: "merge" }],
  },
  {
    name: "tags of titles that are gone",
    tables: {
      content_meta: TWENTY,
      content_genres: [tag(1, "movie_1", "Drama"), tag(2, "movie_gone", "Drama", 0), tag(3, "series_15", "Action"), tag(4, "movie_gone2", "Action")],
      content_countries: [tag(1, "movie_2", "India"), tag(2, "movie_gone", "India")],
      content_themes: [tag(1, "movie_gone", "Heist"), tag(2, "movie_3", "Heist"), tag(3, "movie_gone3", "Heist", 0)],
    },
    steps: [{ do: "orphans" }, { do: "orphans" }],
  },
  {
    name: "genders asked of TMDB",
    tables: {
      people: [
        ...unknown(range(6, 11)), ...unknown(range(12, 16)), ...unknown(range(17, 20)), ...unknown(range(21, 23)), ...unknown(range(24, 25)), ...unknown([26]),
        person(4, 1004, "Person 4", { gender: 2 }), person(5, 1005, "Person 5", { gender: 0 }), person(31, null, "Name Only"),
      ],
      title_people: [
        ...lists("movie:abc", range(6, 11)),
        ...lists("movie:900", [...range(12, 16), 4, 5, 31]),
        ...lists("series:901", range(17, 20)), ...lists("movie:902", range(21, 23)), ...lists("movie:903", range(24, 25)), ...lists("movie:904", [26]),
        credit("movie_5", 31),
      ],
    },
    steps: [
      { do: "genders", world: GENDERS_WORLD_1 },
      // TMDB answers for what was missing; the titles with nothing to ask are not asked.
      { do: "genders", world: { ...GENDERS_WORLD_2, "/tv/904?language=en-US": MISSING } },
      { do: "genders", world: {} },
    ],
  },
  {
    name: "a person page",
    tables: {
      people: [
        person(1, 11, "Ann Actor", { photo: "/old.jpg" }),
        person(2, 12, "Ben Player", { biography: "Kept", gender: 2, detailsCheckedAt: stored(START - 5 * DAY + 4 * 61_007) }),
        person(3, 13, "Cat Cast", { photo: "/cat.jpg", gender: 2, biography: "Old", detailsCheckedAt: new RealDate(START - 31 * DAY).toISOString() }),
        person(4, null, "Dee Name", { photo: "http://nfo.invalid/dee.jpg", biography: "From an NFO" }),
        person(5, 15, "Eve Gone"), person(6, 16, "Fay Broken"),
        person(7, 17, "Gus Stale", { gender: 0, photo: "/gus.jpg", biography: "Old", detailsCheckedAt: stored(START - 40 * DAY) }),
        person(8, 18, "Hal Idless"), person(9, 19, "Ida Genderless"), person(10, 20, "Jo Nonbinary"), person(11, 21, "Kay Noimage"),
        person(12, 22, "Lee Fresh", { gender: 1, biography: "Kept", detailsCheckedAt: stored(START - 29 * DAY - 3_600_000) }),
      ],
    },
    steps: [
      { do: "person", id: 1, world: { "/person/11?language=en-US": ok({ id: 11, name: "Ann Actor", biography: "  Born somewhere.\nTwice.  ", known_for_department: "Acting", birthday: "1980-02-03", deathday: null, place_of_birth: "Springfield", profile_path: "/ann.jpg", gender: 1 }) } },
      { do: "person", id: 1 },
      { do: "person", id: 2 },
      { do: "person", id: 3, world: { "/person/13?language=en-US": ok({ id: 13, name: "Cat Cast", biography: "", known_for_department: "Directing", birthday: "", deathday: "2020-01-01", place_of_birth: null, profile_path: "", gender: 0 }) } },
      { do: "person", id: 4 },
      { do: "person", id: 5, world: { "/person/15?language=en-US": MISSING } },
      { do: "person", id: 6, world: { "/person/16?language=en-US": BROKEN } },
      { do: "person", id: 7, world: { "/person/17?language=en-US": ok({ id: 17, biography: "   ", profile_path: null, gender: 1 }) } },
      { do: "person", id: 8, world: { "/person/18?language=en-US": ok({ name: "No id" }) } },
      { do: "person", id: 9, world: { "/person/19?language=en-US": ok({ id: 19, biography: "No gender field.", profile_path: "no-slash.jpg" }) } },
      { do: "person", id: 10, world: { "/person/20?language=en-US": ok({ id: 20, biography: "Zero.", gender: 0 }) } },
      { do: "person", id: 11, world: { "/person/21?language=en-US": ok({ id: 21, biography: "Fotos", profile_path: "/k.jpg", gender: 9 }) } },
      { do: "person", id: 12, world: { "/person/22?language=en-US": AWAY } },
      { do: "sql", sql: "UPDATE people SET detailsCheckedAt = NULL WHERE id = 12" },
      { do: "person", id: 12, world: { "/person/22?language=en-US": AWAY } },
      { do: "person", id: 99 },
    ],
  },
];

const TABLES: Record<string, string> = {
  content_meta: "id", content_genres: "id", content_countries: "id", content_themes: "id", people: "id", title_people: "rowid",
};
/** Tables of which a step records only the rows that changed or went, by this column. */
const BY_KEY: Record<string, string> = { people: "id" };

async function main() {
  (axios as any).get = outside;
  const { initDB, databasePath } = await import("../../../src/db");
  await initDB();
  const { loadSettings, saveSetting } = await import("../../../src/config/settings");
  await loadSettings();
  const { tidyPeople, mergeNameOnlyPeople, personDetails } = await import("../../../src/content/people");
  const { fetchPerson } = await import("../../../src/content/tmdb");
  const { fillPeopleGenders } = await import("../../../src/content/peopleGender");
  const { removeOrphanTags } = await import("../../../src/content/tags");

  // Rows as SQLite holds them: Sequelize would turn dates and JSON into values.
  const sqlite3 = ((await import("sqlite3")) as any).default;
  const raw = await new Promise<any>((done, fail) => { const db = new sqlite3.Database(databasePath, (e: any) => (e ? fail(e) : done(db))); });
  raw.configure("busyTimeout", 5000);
  const q = (sql: string, args: any[] = []) => new Promise<Row[]>((done, fail) => raw.all(sql, args, (e: any, rows: Row[]) => (e ? fail(e) : done(rows))));
  await q("PRAGMA foreign_keys=OFF");
  const insert = (table: string, row: Row) => q(`INSERT INTO \`${table}\` (${Object.keys(row).map((c) => `\`${c}\``).join(", ")}) VALUES (${Object.keys(row).map(() => "?").join(", ")})`, Object.values(row));
  const full = async (sql: string): Promise<Row[]> => (await q(sql)).map((r) => Object.fromEntries(Object.entries(r).filter(([, v]) => v !== null)));
  const dump = async () => {
    const out: Record<string, Row[]> = {};
    for (const [t, order] of Object.entries(TABLES)) out[t] = await full(`SELECT * FROM \`${t}\` ORDER BY ${order}`);
    return out;
  };

  async function take(step: Step): Promise<any> {
    switch (step.do) {
      case "tidy": return await tidyPeople();
      case "merge": return await mergeNameOnlyPeople();
      case "orphans": return await removeOrphanTags();
      case "genders": return await fillPeopleGenders();
      case "person": return await personDetails(step.id, fetchPerson);
      case "sql": await q(step.sql); return undefined;
      default: throw new Error(step.do);
    }
  }

  const out: any[] = [];
  for (const s of SCENARIOS) {
    for (const t of [...Object.keys(TABLES), "sqlite_sequence"]) await q(`DELETE FROM \`${t}\``);
    clock = START;
    await saveSetting("tmdbToken", "made-up");
    for (const [t, rows] of Object.entries(s.tables)) for (const r of rows) await insert(t, r);
    let known = await dump();
    const recorded: any = { name: s.name, before: known, steps: [] };
    for (const step of s.steps) {
      clock += 61_007;
      begun = clock;
      asks = [];
      unplanned = [];
      world = { ...step.world };
      const answer = await take(step);
      if (unplanned.length) throw new Error(`${s.name}: TMDB was asked what the scenario does not say: ${unplanned.join(", ")}`);
      const { world: _, ...told } = step;
      const now = await dump();
      const after: Record<string, any> = {};
      for (const [t, rows] of Object.entries(now)) {
        if (JSON.stringify(rows) === JSON.stringify(known[t])) continue;
        const by = BY_KEY[t];
        const old = new Map(known[t].map((x) => [x[by], JSON.stringify(x)]));
        after[t] = !by ? rows : { set: rows.filter((x) => old.get(x[by]) !== JSON.stringify(x)), gone: [...old.keys()].filter((k) => !rows.some((x) => x[by] === k)) };
      }
      recorded.steps.push({ ...told, now: begun, asks, ...(answer !== undefined ? { answer } : {}), after });
      known = now;
    }
    out.push(recorded);
  }
  const text = JSON.stringify({ scenarios: out }) + "\n";
  const file = path.join(here, "people-jobs.json");
  if (text.length > 400_000) throw new Error(`people-jobs.json would be ${text.length} bytes`);
  fs.writeFileSync(file, text);
  console.log(`people-jobs.json: ${out.length} scenarios, ${out.reduce((n, s) => n + s.steps.length, 0)} steps, ${out.reduce((n, s) => n + s.steps.reduce((m: number, x: any) => m + x.asks.length, 0), 0)} questions, ${fs.statSync(file).size} bytes`);
  for (const s of out) console.log(`  ${s.name}: ${s.steps.map((x: any) => `${x.do} ${x.asks.length}`).join(", ")}`);
}

main().then(() => process.exit(0), (e) => { console.error(e); process.exit(1); });
