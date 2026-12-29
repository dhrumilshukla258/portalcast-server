// Writes rust/tests/cases/people-browse.json and the snapshot file it reads
// (rust/tests/cases/catalog/browse-<version>.bin): what Node's People tab gives
// (src/content/peopleSearch.ts browsePeople, with genders and role counts read from the database
// as content/people.ts readGenders / readRoleCounts) over about 250 people credited on 100
// titles (photos packed, full URL, empty, none; genders 0-3 and none; directors, creators and
// writers, a person with two director rows on one title). Per case: role, kind, offset, limit,
// which boost (or none) and the answer (people as the JSON text of each hit, photo as unpacked,
// total, counts as JSON text, genderReady). Also the boosts as viewerCastBoost makes them from
// content ids (peopleOfTitles + the 3x recent lift), and Math.log2 of weights as exact bit
// patterns. The tables Rust reads (people, title_people, content_meta) are dumped.
// rust/crates/discover/src/people_search.rs must give the same answers.
// Run: node scripts/in-temp.mjs rust/tests/cases/gen-people-browse.ts
import fs from "fs";
import os from "os";
import path from "path";

process.env.SQLITE_DB_PATH = fs.mkdtempSync(path.join(os.tmpdir(), "pc-gen-people-browse-"));
const here = path.dirname(new URL(import.meta.url).pathname.replace(/^\/([A-Za-z]:)/, "$1"));

const AT = "2026-12-22 10:00:00.000 +00:00";

function rng(seed: number) {
  return () => {
    seed = (seed + 0x6d2b79f5) | 0;
    let t = Math.imul(seed ^ (seed >>> 15), 1 | seed);
    t = (t + Math.imul(t ^ (t >>> 7), 61 | t)) ^ t;
    return ((t ^ (t >>> 14)) >>> 0) / 4294967296;
  };
}
const rand = rng(20261223);
const pick = <T,>(a: T[]) => a[Math.floor(rand() * a.length)];

const FIRST = ["Tom", "Tim", "Tony", "Anna", "Ana", "Mohan", "Fahad", "Amélie", "José", "Zoë", "Seán", "Conan", "Dev", "Lee", "Li", "Maya", "Omar", "Priya", "Sven", "Yuki", "Hana", "Ravi", "Nina", "Otto", "Ines", "Luca", "Sam", "Samir", "Salma", "Kim"];
const LAST = ["Khan", "Hanks", "Hanson", "Smith", "O'Connor", "Faasil", "Nair", "Roberts", "Müller", "García", "Lee", "Kapoor", "Chan", "Baker", "Stone", "Rivera", "Nguyen", "Brandt", "Kowalski", "Okafor", "Silva", "Petrov", "Tanaka", "Quinn"];

interface P { id: number; name: string; photo: string | null; gender: number | null }
const people: P[] = [];
const N_PEOPLE = 250;
for (let i = 0; i < N_PEOPLE; i++) {
  const r = i % 6;
  const photo = r === 0 ? null : r === 1 ? `http://photos.invalid/p${i}.jpg` : r === 2 ? "" : `/ph${i}.jpg`;
  const g = [null, 1, 2, 2, 0, 3, 1, 2][i % 8];
  people.push({ id: i + 1 + (i % 9 === 0 ? 500 : 0), name: `${pick(FIRST)} ${pick(LAST)}`, photo, gender: g });
}

interface Credit { key: string; person: number; kind: string; role: string | null; order: number }
const credits: Credit[] = [];
const seen = new Set<string>();
const add = (key: string, person: number, kind: string, role: string | null, order: number) => {
  const u = `${key}|${kind}|${person}|${role ?? ""}`;
  if (seen.has(u)) return;
  seen.add(u);
  credits.push({ key, person, kind, role, order });
};
const skewed = () => people[Math.floor(Math.pow(rand(), 1.7) * people.length)].id;
const TITLES: { id: string; type: "movie" | "series"; tmdb: number | null; key: string }[] = [];
for (let i = 1; i <= 100; i++) {
  const type = i % 3 === 0 ? "series" : "movie";
  const tmdb = i % 11 === 0 ? null : 1000 + i;
  const id = `${type}_${i}`;
  TITLES.push({ id, type, tmdb, key: tmdb ? `${type}:${tmdb}` : id });
}
for (const t of TITLES) {
  const n = 8 + Math.floor(rand() * 6);
  for (let o = 0; o < n; o++) add(t.key, skewed(), "cast", null, o);
  const d = skewed();
  add(t.key, d, "director", null, 0);
  if (rand() < 0.2) add(t.key, d, "director", "co", 0); // two rows, one title: counts once as a director
  if (rand() < 0.4) add(t.key, skewed(), "director", null, 1);
  for (let w = 0; w < 1 + Math.floor(rand() * 2); w++) add(t.key, skewed(), "writer", null, w);
  if (t.type === "series") add(t.key, skewed(), "creator", null, 0);
}
add(TITLES[0].key, 12, "cast", null, 30); // a minor credit only

const f64bits = (x: number) => {
  const b = new DataView(new ArrayBuffer(8));
  b.setFloat64(0, x);
  return b.getBigUint64(0).toString(16).padStart(16, "0");
};

async function main() {
  const { initDB, sequelize } = await import("../../../src/db");
  await initDB();
  const { loadSettings, saveSetting } = await import("../../../src/config/settings");
  await loadSettings();
  await saveSetting("catalogSnapshot", true);
  const run = (sql: string, replacements: unknown[] = []) => sequelize.query(sql, { replacements });
  const { ConfigProfile } = await import("../../../src/models/ConfigProfile");
  const { Genre } = await import("../../../src/models/Genre");
  const { xtreamCache } = await import("../../../src/services/xtreamCache");

  await ConfigProfile.destroy({ where: {} });
  for (const pid of [1, 2]) await run("INSERT INTO config_profiles (id, name, isActive, config, createdAt, updatedAt) VALUES (?, ?, ?, '{}', ?, ?)", [pid, `P${pid}`, pid === 1 ? 1 : 0, AT, AT]);
  await ConfigProfile.update({ name: "touch" }, { where: { id: 99 } });
  await run("INSERT INTO genres (id, title, number, alias, censored, type, profileId, createdAt, updatedAt) VALUES (?, ?, 1, ?, 0, ?, ?, ?, ?)", ["1_movie_10", "T 1_movie_10", "1_movie_10", "movie", 1, AT, AT]);
  await Genre.update({ title: "touch" }, { where: { id: "none" } });
  const { setChangeCapture } = await import("../../../src/content/catalog/changes");
  await setChangeCapture(sequelize, true);
  const list = Array.from({ length: 10 }, (_, i) => ({ num: i, name: `Title ${i}`, stream_type: "movie", stream_id: i + 1, stream_icon: `http://portal.invalid/${i}.jpg`, rating: "7", added: "1700000000", category_id: "10" }));
  await xtreamCache.set("vod_streams_10", list);

  for (const t of TITLES) await run("INSERT INTO content_meta (id, type, tmdbId, createdAt, updatedAt) VALUES (?, ?, ?, ?, ?)", [t.id, t.type, t.tmdb, AT, AT]);
  for (const p of people) await run("INSERT INTO people (id, name, photo, gender) VALUES (?, ?, ?, ?)", [p.id, p.name, p.photo, p.gender]);
  for (const c of credits) await run("INSERT INTO title_people (titleKey, personId, kind, role, sortOrder) VALUES (?, ?, ?, ?, ?)", [c.key, c.person, c.kind, c.role, c.order]);

  const { startCatalogSnapshot, catalogSnapshot } = await import("../../../src/content/catalog/store");
  await startCatalogSnapshot();
  const snap = catalogSnapshot();
  if (!snap) throw new Error("no snapshot");
  const dir = path.join(here, "catalog");
  for (const f of fs.readdirSync(dir)) if (/^browse-\d+\.bin$/.test(f)) fs.rmSync(path.join(dir, f));
  const { dataDir } = await import("../../../src/infra/paths");
  const built = fs.readdirSync(path.join(dataDir, "catalog")).filter((f) => f.endsWith(".bin"));
  if (built.length !== 1) throw new Error(`snapshot files: ${built}`);
  const file = `browse-${snap.version}.bin`;
  fs.copyFileSync(path.join(dataDir, "catalog", built[0]), path.join(dir, file));

  const { browsePeople, PEOPLE_ROLES, PEOPLE_KINDS } = await import("../../../src/content/peopleSearch");
  const { peopleOfTitles } = await import("../../../src/content/people");

  // Boosts, as viewerCastBoost (routes/discover/index.ts) makes them.
  const castBoost = async (all: string[], recent: string[]) => {
    const [a, r] = await Promise.all([peopleOfTitles(all), peopleOfTitles(recent)]);
    const boost = new Map(a);
    for (const [id, n] of r) boost.set(id, (boost.get(id) ?? 0) + 3 * n);
    return boost;
  };
  const ids = TITLES.map((t) => t.id);
  const many = [...ids, ...ids.slice(0, 10), ...Array.from({ length: 330 }, (_, i) => `movie_${9000 + i}`)]; // repeated and unknown ids, past 400
  const boostInputs: { all: string[]; recent: string[] }[] = [
    { all: ids.slice(0, 30), recent: ids.slice(0, 5) },
    { all: ids.slice(40, 90), recent: ids.slice(60, 70) },
    { all: many, recent: ["movie_1", "movie_1", "series_3", "movie_77777"] },
    { all: [], recent: [] },
    { all: ["movie_9999"], recent: ids.slice(0, 3) },
  ];
  const boosts = [];
  for (const b of boostInputs) boosts.push({ ...b, boost: [...(await castBoost(b.all, b.recent))] });

  const cases: unknown[] = [];
  let withPeople = 0;
  const record = async (role: any, kind: any, offset: number, limit: number, boost: number | null) => {
    const r = await browsePeople(role, offset, limit, boost === null ? undefined : new Map(boosts[boost].boost as [number, number][]), kind);
    if (!r) throw new Error("no result");
    if (r.people.length) withPeople++;
    cases.push({ role, kind, offset, limit, boost, people: r.people.map((p) => JSON.stringify(p)), total: r.total, counts: JSON.stringify(r.counts), genderReady: r.genderReady });
  };
  for (const role of PEOPLE_ROLES) for (const kind of PEOPLE_KINDS) {
    await record(role, kind, 0, 8, null);
    await record(role, kind, 8, 8, null);
    await record(role, kind, 16, 8, null);
    await record(role, kind, 1000, 8, null);
    await record(role, kind, 0, 8, 0);
    await record(role, kind, 4, 8, 1);
  }
  for (let b = 2; b < boosts.length; b++) for (const [role, kind] of [["all", "all"], ["actor", "movie"], ["director", "series"], ["writer", "all"]]) await record(role, kind, 0, 8, b);
  for (const [role, kind] of [["all", "all"], ["actress", "all"], ["all", "movie"]]) await record(role, kind, 0, 60, null);

  const log2: [number, string][] = [];
  const lr = rng(5);
  for (let x = 2; x <= 600; x++) log2.push([x, f64bits(Math.log2(x))]);
  for (let k = 0; k < 900; k++) { const x = 601 + Math.floor(lr() * 99_400); log2.push([x, f64bits(Math.log2(x))]); }

  const tables = {
    content_meta: TITLES.map((t) => ({ id: t.id, type: t.type, ...(t.tmdb ? { tmdbId: t.tmdb } : {}) })),
    people: people.map((p) => ({ id: p.id, name: p.name, photo: p.photo, gender: p.gender })),
    title_people: credits.map((c) => ({ titleKey: c.key, personId: c.person, kind: c.kind, ...(c.role ? { role: c.role } : {}), sortOrder: c.order })),
  };
  fs.writeFileSync(path.join(here, "people-browse.json"), JSON.stringify({ file, tables, boosts, cases, log2 }) + "\n");
  const size = fs.statSync(path.join(here, "people-browse.json")).size;
  console.log(`${file}: ${fs.statSync(path.join(dir, file)).size} bytes; json ${size} bytes, ${cases.length} cases, ${withPeople} with people, ${boosts.map((b) => b.boost.length)} boost sizes`);
  const all = cases.filter((c: any) => c.role === "all" && c.kind === "all" && c.offset === 0 && c.boost === null)[0] as any;
  console.log("counts (all/all):", all.counts, "total", all.total);
  await sequelize.close();
}

main().then(() => process.exit(0), (e) => { console.error(e); process.exit(1); });
