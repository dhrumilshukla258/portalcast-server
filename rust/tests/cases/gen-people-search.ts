// Writes rust/tests/cases/people-search.json and the snapshot file it reads
// (rust/tests/cases/catalog/people-<version>.bin): what Node's people search gives
// (src/content/peopleSearch.ts searchPeople) over about 300 people credited on about 120 titles
// (major and minor credits, directors, creators, writers, packed and full-URL photos, none,
// equal popularity, one-word names, accents and apostrophes, two people with one name), read
// from the catalog snapshot's ps.* sections. Each case: the query, the limit and what Node
// answered (people as the JSON text of each hit, with the photo as unpacked, not yet proxied;
// featured as {id, name}). Queries Rust leaves to Node (non-ASCII) carry `node: true`.
// rust/crates/discover/src/people_search.rs must give the same hits, or None for the `node` ones.
// Run: node scripts/in-temp.mjs rust/tests/cases/gen-people-search.ts
import fs from "fs";
import os from "os";
import path from "path";

process.env.SQLITE_DB_PATH = fs.mkdtempSync(path.join(os.tmpdir(), "pc-gen-people-search-"));
const here = path.dirname(new URL(import.meta.url).pathname.replace(/^\/([A-Za-z]:)/, "$1"));

const AT = "2026-12-15 10:00:00.000 +00:00";

// Seeded generator (mulberry32): the same data every run.
function rng(seed: number) {
  return () => {
    seed = (seed + 0x6d2b79f5) | 0;
    let t = Math.imul(seed ^ (seed >>> 15), 1 | seed);
    t = (t + Math.imul(t ^ (t >>> 7), 61 | t)) ^ t;
    return ((t ^ (t >>> 14)) >>> 0) / 4294967296;
  };
}
const rand = rng(20261222);
const pick = <T,>(a: T[]) => a[Math.floor(rand() * a.length)];

const FIRST = ["Tom", "Tim", "Tony", "Anna", "Ana", "Mohan", "Fahad", "Amélie", "José", "Zoë", "Seán", "Conan", "Dev", "Lee", "Li", "Maya", "Omar", "Priya", "Sven", "Yuki", "Hana", "Ravi", "Nina", "Otto", "Ines", "Luca", "Sam", "Samir", "Salma", "Kim"];
const LAST = ["Khan", "Hanks", "Hanson", "Hankins", "Smith", "O'Connor", "D'Souza", "Faasil", "Nair", "Roberts", "Müller", "García", "Lee", "Kapoor", "Chan", "Baker", "Stone", "Rivera", "Nguyen", "Brandt", "Kowalski", "Andersen", "Okafor", "Silva", "Petrov", "Haddad", "Tanaka", "Quinn", "Moreau", "Bianchi"];

interface P { id: number; name: string; photo: string | null }
const people: P[] = [];
const photoFor = (i: number): string | null => {
  const r = i % 6;
  if (r === 0) return null;
  if (r === 1) return `http://photos.invalid/p${i}.jpg`;
  if (r === 2) return "";
  return `/ph${i}.jpg`;
};
// Fixed people first (ids 1..).
const FIXED = ["Shah Rukh Khan", "Mohanlal", "Mohan", "Fahadh Faasil", "Tom Hanks", "Tom Hanks", "Madonna", "Cher", "Prince", "Tom Hardy", "Tommy Lee Jones", "Salman Khan", "Aamir Khan", "Khan Chittenden", "Amélie Poulain", "Seán O'Brien", "Zoë Saldaña", "Ng", "Al Pacino", "Jean-Luc Picard", "Sofía D'Angelo"];
for (const n of FIXED) people.push({ id: people.length + 1, name: n, photo: photoFor(people.length) });
while (people.length < 300) {
  const name = `${pick(FIRST)} ${pick(LAST)}`;
  const id = people.length + 1 + (people.length % 7 === 0 ? 1000 : 0); // ids not dense
  people.push({ id, name, photo: photoFor(people.length) });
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
// Popularity skew: low indexes are picked far more often.
const skewed = () => people[Math.floor(Math.pow(rand(), 2.2) * people.length)].id;
const TITLES: { id: string; type: "movie" | "series"; tmdb: number | null; key: string }[] = [];
for (let i = 1; i <= 120; i++) {
  const type = i % 4 === 0 ? "series" : "movie";
  const tmdb = i % 17 === 0 ? null : 1000 + i;
  const id = `${type}_${i}`;
  const key = tmdb ? `${type}:${tmdb}` : id;
  TITLES.push({ id, type, tmdb, key });
}
for (const t of TITLES) {
  const n = 8 + Math.floor(rand() * 8);
  for (let o = 0; o < n; o++) add(t.key, skewed(), "cast", rand() < 0.7 ? `Role ${o}` : null, o);
  add(t.key, skewed(), "director", null, 0);
  if (rand() < 0.4) add(t.key, skewed(), "director", null, 0);
  for (let w = 0; w < 1 + Math.floor(rand() * 2); w++) add(t.key, skewed(), "writer", null, w);
  if (t.type === "series") add(t.key, skewed(), "creator", null, 0);
}
// Hand-made credits: Mohanlal leads (featured), Mohan has a couple, Fahadh Faasil, the two Tom Hanks, equal-popularity one-word names.
const T = (n: number) => TITLES[n].key;
for (let n = 0; n < 40; n++) add(T(n), 2, "cast", "Lead", 0);
for (let n = 40; n < 42; n++) add(T(n), 3, "cast", "Side", 1);
for (let n = 0; n < 12; n++) add(T(n), 4, "cast", "F", 2);
for (let n = 50; n < 60; n++) add(T(n), 5, "cast", "Forrest", 0);
for (let n = 60; n < 66; n++) add(T(n), 6, "cast", "Other", 0);
for (const id of [7, 8, 9]) for (let n = 70; n < 74; n++) add(T(n), id, "cast", "Self", 3);
add(T(100), 17, "cast", "Minor", 25); // only minor credits: not in the index
add(T(101), 18, "writer", null, 0);
add(T(102), 19, "cast", "Minor", 10);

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
  const list = TITLES.filter((t) => t.type === "movie").slice(0, 20).map((t, i) => ({ num: i, name: `Title ${i}`, stream_type: "movie", stream_id: i + 1, stream_icon: `http://portal.invalid/${i}.jpg`, rating: "7", added: "1700000000", category_id: "10" }));
  await xtreamCache.set("vod_streams_10", list);

  for (const t of TITLES) {
    await run("INSERT INTO content_meta (id, type, tmdbId, createdAt, updatedAt) VALUES (?, ?, ?, ?, ?)", [t.id, t.type, t.tmdb, AT, AT]);
  }
  for (const p of people) await run("INSERT INTO people (id, tmdbPersonId, name, photo) VALUES (?, ?, ?, ?)", [p.id, 50000 + p.id, p.name, p.photo]);
  for (const c of credits) await run("INSERT INTO title_people (titleKey, personId, kind, role, sortOrder) VALUES (?, ?, ?, ?, ?)", [c.key, c.person, c.kind, c.role, c.order]);

  const { startCatalogSnapshot, catalogSnapshot } = await import("../../../src/content/catalog/store");
  await startCatalogSnapshot();
  const snap = catalogSnapshot();
  if (!snap) throw new Error("no snapshot");
  const dir = path.join(here, "catalog");
  for (const f of fs.readdirSync(dir)) if (/^people-\d+\.bin$/.test(f)) fs.rmSync(path.join(dir, f));
  const { dataDir } = await import("../../../src/infra/paths");
  const built = fs.readdirSync(path.join(dataDir, "catalog")).filter((f) => f.endsWith(".bin"));
  if (built.length !== 1) throw new Error(`snapshot files: ${built}`);
  const file = `people-${snap.version}.bin`;
  fs.copyFileSync(path.join(dataDir, "catalog", built[0]), path.join(dir, file));

  const { searchPeople } = await import("../../../src/content/peopleSearch");

  // Queries.
  const qs: { query: string; node?: boolean }[] = [];
  const add2 = (query: string, _was = false) => qs.push({ query });
  const typo = (w: string, kind: number) => {
    const i = Math.floor(w.length / 2);
    if (kind === 0) return w.slice(0, i) + w.slice(i + 1);
    if (kind === 1) return w.slice(0, i - 1) + w[i] + w[i - 1] + w.slice(i + 1);
    if (kind === 2) return w.slice(0, i) + (w[i] === "q" ? "z" : "q") + w.slice(i + 1);
    return w.slice(0, i) + "q" + w.slice(i);
  };
  const ascii = (s: string) => s.normalize("NFKD").replace(/[̀-ͯ]/g, "").toLowerCase().replace(/['’`]/g, "").replace(/[^a-z0-9]+/g, " ").trim();
  const pr = rng(11);
  for (let n = 0; n < 24; n++) {
    const name = ascii(people[Math.floor(pr() * people.length)].name);
    const ws = name.split(" ").filter(Boolean);
    if (ws.length === 0) continue;
    const longest = ws.reduce((a, b) => (b.length > a.length ? b : a));
    add2(name);
    add2(ws[0]);
    add2(ws[0].slice(0, 3));
    add2(ws[ws.length - 1]);
    if (ws.length > 1) { add2(ws[0] + ws[1]); add2([...ws].reverse().join(" ")); add2(`${ws[0]} ${ws[1].slice(0, 2)}`); }
    if (longest.length >= 4) add2(typo(longest, n % 4));
  }
  for (const q of ["t", "to", "tom", "sh", "d", "de", "a", "k", "ka", "ma", "li", "ng", "al", "x", "z", "1"]) add2(q);
  for (const q of ["shah rukh", "shahrukh", "shah rukh khan", "shahrukh khan", "rukh", "khan", "kahn", "salman", "mohanlal", "mohan", "mohanla", "mohanal", "mohan lal", "fahadh faasil", "fahad fasil", "fahad faasil", "fahadh fasil", "faasil",
    "tom hanks", "tom han", "tom hank", "tom ha", "hanks tom", "hankss", "tom", "tommy", "tommy lee", "tommy lee jones", "lee jones", "madonna", "madona", "cher", "chr", "prince", "princ", "tom hardy", "hardy", "tomhardy",
    "khan chittenden", "chittenden", "o'brien", "obrien", "sean o'brien", "sean obrien", "d'angelo", "dangelo", "sofia", "jean luc", "jeanluc picard", "picard", "al pacino", "pacino", "alpacino", "qqqzzz", "tom qqqzzz", "zzzz yyyy",
    "  tom  ", "tom,hanks", "tom-hanks", "tom & hanks", "tom and hanks", "zoe", "zoe saldana", "saldana", "amelie", "poulain", "garcia", "muller", "o connor", "oconnor", "d souza", "dsouza"]) add2(q);
  for (const q of ["amélie", "José", "Zoë Saldaña", "Seán O’Brien", "日本語", "ñ", "Müller", "García", "ø", "ſhah"]) add2(q, true);
  for (const q of ["", "   ", "!!!", "&", "'", "a b", "t h"]) add2(q);

  const LIMITS = [30, 5, 1, 60, 10];
  const cases: unknown[] = [];
  let hits = 0, featuredN = 0;
  qs.forEach((q, i) => {
    const limit = LIMITS[i % LIMITS.length];
    for (const lim of i % 7 === 0 ? [limit, 30] : [limit]) {
      const r = searchPeople(q.query, lim);
      if (r.people.length) hits++;
      if (r.featured) featuredN++;
      cases.push({
        query: q.query, limit: lim, ...(q.node ? { node: true } : {}),
        people: r.people.map((p) => JSON.stringify(p)),
        featured: r.featured ? { id: r.featured.id, name: r.featured.name } : null,
      });
    }
  });
  fs.writeFileSync(path.join(here, "people-search.json"), JSON.stringify({ file, cases }) + "\n");
  console.log(`${file}: ${fs.statSync(path.join(dir, file)).size} bytes, ${cases.length} cases, ${hits} with hits, ${featuredN} featured`);
  await sequelize.close();
}

main().then(() => process.exit(0), (e) => { console.error(e); process.exit(1); });
