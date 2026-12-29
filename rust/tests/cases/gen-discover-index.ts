// Writes rust/tests/cases/discover-index.json: what src/content/discoverIndex.ts gives for a
// database of ~300 titles in ~200 groups: the ids by rank, facets for all / movie / series,
// categoryCounts, browse pages (each filter alone and combined) and recommendations, all from the
// real exported functions. The tables Rust reads are dumped as {table: rows}; the tag tables'
// unique indexes are dropped first so duplicate tag rows can be recorded (Rust does the same).
// Run: node scripts/in-temp.mjs rust/tests/cases/gen-discover-index.ts
import fs from "fs";
import os from "os";
import path from "path";

process.env.JWT_SECRET = "test-secret-for-the-discover-index-cases-only-9876543210";
process.env.SQLITE_DB_PATH = fs.mkdtempSync(path.join(os.tmpdir(), "pc-gen-discover-index-"));
const here = path.dirname(new URL(import.meta.url).pathname.replace(/^\/([A-Za-z]:)/, "$1"));

const AT = "2026-12-22 10:00:00.000 +00:00";
const PROFILE = 7;
const TABLES = ["content_meta", "content_genres", "content_countries", "content_themes", "genres"];

// A small fixed-seed generator (mulberry32), so the file is the same every run.
let seed = 0x1d15c0;
const rand = () => {
  seed |= 0; seed = (seed + 0x6d2b79f5) | 0;
  let t = Math.imul(seed ^ (seed >>> 15), 1 | seed);
  t = (t + Math.imul(t ^ (t >>> 7), 61 | t)) ^ t;
  return ((t ^ (t >>> 14)) >>> 0) / 4294967296;
};
const pick = <T>(xs: T[]): T => xs[Math.floor(rand() * xs.length)];
const chance = (p: number) => rand() < p;

const BASES = ["Dream", "River", "Night", "Lotus", "Storm", "Garden", "Echo", "Mirror", "Harbor", "Falcon", "Silver", "Monsoon", "Crown", "Shadow", "Orchid", "Comet"];
const GENRES = ["Drama", "Action", "Comedy", "Horror", "Thriller", "Romance", "Sci-Fi", "Documentary", "Family"];
const COUNTRIES = ["India", "United States", "South Korea", "United Kingdom"];
const THEMES = ["Heist", "Revenge", "Love"];
const LANGS = ["en", "hi", "ta", "ko", "gu", "", null, null, "hi"];
const CATEGORIES = ["18", "19", "20", "21", "30", "40", "41", "42", "50", "22", "23", "77", "local", null, ""];
const DATES = ["2026-12-01 10:00:00.000 +00:00", "2026-12-02 10:00:00.000 +00:00", "2026-12-03 10:00:00.000 +00:00", "2026-11-20 08:30:00.000 +00:00",
  "2026-11-21 08:30:00.000 +00:00", "2026-10-01 00:00:00.000 +00:00", "2026-09-15 12:00:00.000 +00:00", "2026-12-01 10:00:00.000 +00:00"];
const RATINGS: (number | null)[] = [null, null, 0, 5, 4.95, 6.45, 6.5, 7.5, 7.45, 8.95, 9, 9.95, 10, 10.5, -1, 5.04, 6.04];
const VOTES: (number | null)[] = [null, 0, 19, 20, 21, 500, 20000];
const SEPARATORS = ["", "", "", " Hindi", " Tamil Dub", " (2019)", " Dubbed", " Eng Sub", " HD", " 4K", " - Tamil", " | Hindi"];
const CHANNELS = ["", "", "", "", "Zee5 : ", "Star Vijay : ", "Colors - ", "Sony Liv | "];

interface Copy {
  id: string; type: string; name: string; groupKey: string | null; portalCategoryId: string | null; originalLanguage: string | null;
  enrichedAt: string | null; imdbRating: number | null; imdbVotes: number | null; isRepresentative: number;
}
const copies: Copy[] = [];
type Tag = { table: string; contentId: string; value: string; isRepresentative: number };
const tags: Tag[] = [];

const add = (c: Copy) => { copies.push(c); return c; };
const tag = (table: string, contentId: string, value: string, isRepresentative: number) => tags.push({ table, contentId, value, isRepresentative });

// ---- hand-written titles -----------------------------------------------------------------------
const H = (id: string, over: Partial<Copy>) => add({
  id, type: id.startsWith("series") ? "series" : "movie", name: id, groupKey: id, portalCategoryId: null, originalLanguage: null,
  enrichedAt: DATES[0], imdbRating: null, imdbVotes: null, isRepresentative: 1, ...over,
});
// Languages from categories: a movie in a Gujarati category, no TMDB language; "*:id" for a series in a movie-only category.
H("movie_h1", { name: "Kem Cho", portalCategoryId: "18", groupKey: "movie:h1" });
H("movie_h2", { name: "Kem Cho Hindi Dub", portalCategoryId: "19", groupKey: "movie:h2", originalLanguage: "gu" });
H("series_h3", { name: "Zee5 : Ghar", portalCategoryId: "40", groupKey: "series:h3" }); // "*:40" and "series:40" are Hindi
H("movie_h4", { name: "Ambiguous One", portalCategoryId: "41", groupKey: "movie:h4" }); // 41: Hindi in movie, Tamil in series: no language
H("movie_h5", { name: "Subbed One", portalCategoryId: "42", groupKey: "movie:h5" });
H("series_h6", { name: "Korean Thing", portalCategoryId: "30", groupKey: "series:h6" });
H("movie_h7", { name: "Korean Thing Too", portalCategoryId: "30", groupKey: "movie:h7" }); // "*:30" falls back to the series category's
H("movie_h8", { name: "Marathi One", portalCategoryId: "22", groupKey: "movie:h8" }); // genre row id without the profile prefix
H("movie_h9", { name: "Bengali One", portalCategoryId: "23", groupKey: "movie:h9" }); // bare id
H("movie_h10", { name: "Local One", portalCategoryId: "local", groupKey: "movie:h10", imdbRating: 7.5, imdbVotes: 100 });
H("movie_h11", { name: "Null Title Category", portalCategoryId: "50", groupKey: "movie:h11" });
// A group whose copies sit in other categories and carry the rating and the audio.
H("movie_h12", { name: "Shared Group", portalCategoryId: "20", groupKey: "movie:h12", originalLanguage: "en" });
H("movie_h12b", { name: "Shared Group Hindi Dub", portalCategoryId: "19", groupKey: "movie:h12", isRepresentative: 0, imdbRating: 8.95, imdbVotes: 21 });
H("movie_h12c", { name: "Shared Group", portalCategoryId: "18", groupKey: "movie:h12", isRepresentative: 0, imdbRating: 9.95, imdbVotes: 19 });
H("movie_h12d", { name: "Shared Group - Tamil", portalCategoryId: "20", groupKey: "movie:h12", isRepresentative: 0, imdbRating: 6.45, imdbVotes: 20 });
// Same groupKey in both types: the key holds the type.
H("series_h13", { name: "Both Types", groupKey: "shared:key", portalCategoryId: "18", imdbRating: 5, imdbVotes: 20 });
H("movie_h14", { name: "Both Types", groupKey: "shared:key", portalCategoryId: "18", imdbRating: 9, imdbVotes: 20 });
// A group with no representative, a representative with no groupKey, an empty groupKey, a stray type.
H("movie_h15", { name: "No Rep A", groupKey: "movie:h15", isRepresentative: 0, portalCategoryId: "18", imdbRating: 9, imdbVotes: 99 });
H("movie_h16", { name: "No Rep B", groupKey: "movie:h15", isRepresentative: 0, portalCategoryId: "19" });
H("movie_h17", { name: "Rep Without Key", groupKey: null, enrichedAt: null, imdbRating: 8, imdbVotes: 99, originalLanguage: "ta" });
H("movie_h18", { name: "Empty Key", groupKey: "", portalCategoryId: "19" });
H("movie_h19", { name: "Empty Key Copy", groupKey: "", isRepresentative: 0, portalCategoryId: "19", imdbRating: 9, imdbVotes: 99 });
H("movie_h20", { name: "Two Reps A", groupKey: "movie:h20", portalCategoryId: "18" });
H("movie_h21", { name: "Two Reps B", groupKey: "movie:h20", portalCategoryId: "19", imdbRating: 6, imdbVotes: 50 });
H("movie_café", { name: "Café : Noir", groupKey: "movie:cafe", enrichedAt: null });
H("movie_h22", { name: "Zee5 : Sunehri", groupKey: "movie:h22", enrichedAt: null });
H("movie_h23", { name: "Plain Name", groupKey: "movie:h23", enrichedAt: null, originalLanguage: "" });
// Ties in facets: counts equal across values first seen in a non-alphabetical order.
for (let i = 0; i < 6; i++) {
  const id = `movie_t${i}`;
  H(id, { name: `Tie ${i}`, groupKey: `movie:t${i}`, enrichedAt: DATES[1], originalLanguage: i % 2 ? "hi" : "ta" });
  tag("content_genres", id, i < 3 ? "Thriller" : "Action", 1);
  tag("content_genres", id, i < 3 ? "Action" : "Thriller", 1);
  tag("content_countries", id, i % 2 ? "India" : "United Kingdom", 1);
  tag("content_themes", id, i % 2 ? "Love" : "Heist", 1);
}
for (const id of ["movie_h1", "movie_h2", "series_h3", "movie_h12", "movie_h17"]) {
  tag("content_genres", id, "Drama", 1);
  tag("content_genres", id, "Drama", 1); // duplicate row
  tag("content_countries", id, "India", 1);
}
tag("content_genres", "movie_h12b", "Horror", 0); // on a copy that is not representative
tag("content_genres", "movie_h12b", "Horror", 1); // flagged but its title is not representative: no rank
tag("content_genres", "movie_h15", "Horror", 1);
tag("content_genres", "movie_h5", "Horror", 0); // representative title, row flagged 0: not read
tag("content_genres", "movie_h5", "Comedy", 1);
tag("content_themes", "movie_h5", "Revenge", 1);

// ---- generated titles --------------------------------------------------------------------------
const GROUPS = 190;
let counter = 100;
for (let g = 0; g < GROUPS; g++) {
  const type = chance(0.3) ? "series" : "movie";
  const title = `${pick(BASES)} ${pick(BASES)} ${g}`;
  const size = 1 + Math.floor(rand() * 3);
  const noRep = chance(0.08);
  const twoReps = size > 1 && chance(0.05);
  const noKey = size === 1 && chance(0.04);
  for (let k = 0; k < size; k++) {
    const id = `${type}_${counter++}`;
    const rep = !noRep && (k === 0 || (twoReps && k === 1)) ? 1 : 0;
    const c = add({
      id, type,
      name: `${pick(CHANNELS)}${title}${pick(SEPARATORS)}`,
      groupKey: noKey ? null : `${type}:g${g}`,
      portalCategoryId: pick(CATEGORIES),
      originalLanguage: pick(LANGS),
      enrichedAt: chance(0.1) ? null : pick(DATES),
      imdbRating: pick(RATINGS), imdbVotes: pick(VOTES),
      isRepresentative: rep,
    });
    const n = Math.floor(rand() * 4);
    for (let i = 0; i < n; i++) {
      const v = pick(GENRES);
      // Mostly the title's own flag; now and then a flag that disagrees.
      tag("content_genres", c.id, v, chance(0.05) ? 1 - rep : rep);
      if (chance(0.06)) tag("content_genres", c.id, v, rep);
    }
    if (chance(0.5)) tag("content_countries", c.id, pick(COUNTRIES), rep);
    if (chance(0.2)) tag("content_themes", c.id, pick(THEMES), rep);
  }
}

async function main() {
  const { initDB, sequelize } = await import("../../../src/db");
  await initDB();
  const { loadSettings } = await import("../../../src/config/settings");
  await loadSettings();
  const run = (sql: string, replacements: unknown[] = []) => sequelize.query(sql, { replacements });
  const rows = async (sql: string) => (await sequelize.query(sql))[0] as Record<string, unknown>[];
  for (const t of ["genres", "countries", "themes"]) await run(`DROP INDEX IF EXISTS \`idx_content_${t}_value_contentId\``);

  await run("INSERT INTO config_profiles (id, name, description, config, isActive, isEnabled, createdAt, updatedAt) VALUES (?, 'p', '', '{}', 1, 1, ?, ?)", [PROFILE, AT, AT]);
  await run("INSERT INTO config_profiles (id, name, description, config, isActive, isEnabled, createdAt, updatedAt) VALUES (?, 'other', '', '{}', 0, 1, ?, ?)", [PROFILE + 1, AT, AT]);
  const genre = (id: string, title: string | null, type: string, profileId: number) =>
    run("INSERT INTO genres (id, title, number, alias, censored, type, profileId, createdAt, updatedAt) VALUES (?, ?, 0, '', 0, ?, ?, ?, ?)", [id, title, type, profileId, AT, AT]);
  await genre(`${PROFILE}_movie_18`, "GUJARATI | MOVIES", "movie", PROFILE);
  await genre(`${PROFILE}_movie_19`, "HINDI | DUBBED", "movie", PROFILE);
  await genre(`${PROFILE}_movie_20`, "ENGLISH | MOVIES", "movie", PROFILE);
  await genre(`${PROFILE}_movie_21`, "NEW RELEASES", "movie", PROFILE);
  await genre(`${PROFILE}_series_18`, "TAMIL SERIES", "series", PROFILE);
  await genre(`${PROFILE}_series_30`, "KOREAN | SERIES", "series", PROFILE);
  await genre(`${PROFILE}_series_40`, "HINDI | SERIES", "series", PROFILE);
  await genre(`${PROFILE}_movie_40`, "HINDI | MOVIES", "movie", PROFILE);
  await genre(`${PROFILE}_movie_41`, "HINDI MOVIES", "movie", PROFILE);
  await genre(`${PROFILE}_series_41`, "TAMIL SERIES", "series", PROFILE);
  await genre(`${PROFILE}_movie_42`, "ENGLISH SUBS", "movie", PROFILE);
  await genre("movie_22", "MARATHI | MOVIES", "movie", PROFILE);
  await genre("23", "BENGALI | MOVIES", "movie", PROFILE);
  await genre(`${PROFILE}_movie_50`, null, "movie", PROFILE);
  await genre(`${PROFILE}_movie_`, "PUNJABI | MOVIES", "movie", PROFILE); // an empty id after the prefix: skipped
  await genre(`${PROFILE}_channel_18`, "TELUGU | CHANNELS", "channel", PROFILE); // not a movie or series category
  await genre(`${PROFILE + 1}_movie_18`, "TELUGU | MOVIES", "movie", PROFILE + 1); // another profile's
  await genre(`${PROFILE + 1}_movie_77`, "KOREAN | MOVIES", "movie", PROFILE + 1);

  const cols = ["id", "type", "name", "groupKey", "portalCategoryId", "originalLanguage", "enrichedAt", "imdbRating", "imdbVotes", "isRepresentative"] as const;
  for (const c of copies) {
    await run(`INSERT INTO content_meta (${cols.join(", ")}, createdAt, updatedAt) VALUES (${cols.map(() => "?").join(", ")}, ?, ?)`, [...cols.map((k) => c[k]), AT, AT]);
  }
  for (const t of tags) await run(`INSERT INTO ${t.table} (contentId, value, isRepresentative) VALUES (?, ?, ?)`, [t.contentId, t.value, t.isRepresentative]);

  const { getDiscoverIndex, facetsFor, browse, recommend } = await import("../../../src/content/discoverIndex");
  const idx = await getDiscoverIndex();

  const tables: Record<string, unknown> = {};
  for (const t of TABLES) tables[t] = await rows(`SELECT * FROM \`${t}\` ORDER BY rowid`);
  for (const t of ["content_genres", "content_countries", "content_themes"]) {
    tables[t] = (tables[t] as Record<string, unknown>[]);
  }
  // Only what the index reads from content_meta.
  const keep = new Set<string>([...cols, "createdAt", "updatedAt"]);
  tables.content_meta = (tables.content_meta as Record<string, unknown>[]).map((r) => Object.fromEntries(Object.entries(r).filter(([k]) => keep.has(k))));

  const facets = { all: facetsFor(idx), movie: facetsFor(idx, "movie"), series: facetsFor(idx, "series") };
  const categoryCounts = [...idx.categoryCounts].sort((a, b) => (a[0] < b[0] ? -1 : 1));

  // ---- browse ----------------------------------------------------------------------------------
  const all = facetsFor(idx);
  const top = (xs: { value: string }[], i = 0) => xs[i]?.value ?? "none";
  const genre1 = top(all.genres, 0), genre2 = top(all.genres, 1), genre3 = top(all.genres, 2);
  const country1 = top(all.countries), theme1 = top(all.themes), net1 = top(all.networks), net2 = top(all.networks, 1);
  const lang1 = top(all.languages), lang2 = top(all.languages, 1);
  const hiddenIds = [idx.ids[0], idx.ids[3], idx.ids[10], idx.ids[11], "movie_nope", "series_h3"];
  const G = (value: string) => ({ kind: "genre", value });
  const C = (value: string) => ({ kind: "country", value });
  const T = (value: string) => ({ kind: "theme", value });
  const N = (value: string) => ({ kind: "network", value });
  type Q = { type?: string; language?: string; tags?: { kind: string; value: string }[]; exclude?: { kind: string; value: string }[]; hidden?: string[]; minImdb?: number; page?: number; pageSize?: number };
  const QUERIES: [string, Q][] = [
    ["no filter", {}], ["no filter page 2", { page: 2 }], ["no filter page 3 of 25", { page: 3, pageSize: 25 }], ["past the last page", { page: 99 }],
    ["page size 1", { pageSize: 1, page: 5 }], ["movies", { type: "movie" }], ["series", { type: "series" }], ["series page 2", { type: "series", page: 2, pageSize: 10 }],
    ["unknown type", { type: "tv" }], ["language 1", { language: lang1 }], ["language 2", { language: lang2 }], ["language hi", { language: "hi" }],
    ["language ko", { language: "ko" }], ["language gu", { language: "gu" }], ["language unknown", { language: "zz" }], ["language empty", { language: "" }],
    ["language and movies", { language: "hi", type: "movie" }], ["language and series", { language: "ta", type: "series" }],
    ["genre", { tags: [G(genre1)] }], ["genre page 2", { tags: [G(genre1)], page: 2, pageSize: 10 }], ["genre 2", { tags: [G(genre2)] }],
    ["country", { tags: [C(country1)] }], ["theme", { tags: [T(theme1)] }], ["network", { tags: [N(net1)] }], ["network 2", { tags: [N(net2)] }],
    ["two genres", { tags: [G(genre1), G(genre2)] }], ["three genres", { tags: [G(genre1), G(genre2), G(genre3)] }],
    ["genre and country", { tags: [G(genre1), C(country1)] }], ["genre country theme", { tags: [G("Drama"), C("India"), T(theme1)] }],
    ["genre and network", { tags: [G(genre1), N(net1)] }], ["genre and language", { tags: [G(genre1)], language: "hi" }],
    ["genre and type", { tags: [G(genre1)], type: "movie" }], ["genre, language, type", { tags: [G(genre1)], language: lang1, type: "movie" }],
    ["unknown genre", { tags: [G("Nope")] }], ["known and unknown genre", { tags: [G(genre1), G("Nope")] }], ["a genre name as a country", { tags: [C(genre1)] }],
    ["exclude genre", { exclude: [G("Horror")] }], ["exclude two", { exclude: [G(genre1), C(country1)] }], ["exclude unknown", { exclude: [G("Nope")] }],
    ["exclude and genre", { tags: [G(genre2)], exclude: [G(genre1)] }], ["exclude and type", { type: "series", exclude: [G(genre1)] }],
    ["exclude and language", { language: "hi", exclude: [G(genre1)] }],
    ["hidden", { hidden: hiddenIds }], ["hidden and genre", { tags: [G(genre1)], hidden: hiddenIds }], ["hidden and language", { language: "hi", hidden: hiddenIds }],
    ["hidden on page 2", { hidden: hiddenIds, page: 2, pageSize: 10 }],
    ["min imdb 7", { minImdb: 7 }], ["min imdb 8.5", { minImdb: 8.5 }], ["min imdb 9", { minImdb: 9 }], ["min imdb 9.95", { minImdb: 9.95 }], ["min imdb 10", { minImdb: 10 }],
    ["min imdb 11 is no filter", { minImdb: 11 }], ["min imdb 0", { minImdb: 0 }], ["min imdb 6.45", { minImdb: 6.45 }], ["min imdb and genre", { tags: [G(genre1)], minImdb: 6 }],
    ["min imdb and series", { type: "series", minImdb: 5 }], ["min imdb, language, exclude", { minImdb: 5, language: "hi", exclude: [G(genre2)] }],
    ["everything", { type: "movie", language: "hi", tags: [G(genre1)], exclude: [G("Horror")], hidden: hiddenIds, minImdb: 5 }],
    ["tie genres", { tags: [G("Thriller"), G("Action")] }], ["tie country", { tags: [C("India")], type: "movie" }],
  ];
  const browses = QUERIES.map(([name, q]) => {
    const query = { type: q.type, language: q.language, tags: q.tags ?? [], exclude: q.exclude ?? [], hidden: q.hidden ?? [], minImdb: q.minImdb, page: q.page ?? 1, pageSize: q.pageSize ?? 40 };
    const { ids, total } = browse(idx, { ...query, hidden: new Set(query.hidden), tags: query.tags as never, exclude: query.exclude as never });
    return { name, query: { ...query, tags: query.tags.map((t) => [t.kind, t.value]), exclude: query.exclude.map((t) => [t.kind, t.value]) }, ids, total };
  });
  if (browses.filter((b) => b.total > 0).length < 25) throw new Error("too few non-empty browse answers");
  if (!browses.some((b) => b.total === 0 && b.ids.length === 0)) throw new Error("no empty answer");

  // ---- recommend -------------------------------------------------------------------------------
  const watched = [idx.ids[1], idx.ids[2], idx.ids[5], "movie_nope"];
  const R: [string, { genres: string[]; languages?: string[]; type?: string; exclude?: string[]; limit?: number }][] = [
    ["one genre", { genres: [genre1] }], ["three genres", { genres: [genre1, genre2, genre3] }], ["five genres", { genres: ["Drama", "Action", "Comedy", "Horror", "Thriller"] }],
    ["a genre twice", { genres: [genre1, genre1, genre2] }], ["unknown genre", { genres: ["Nope"] }], ["no genres", { genres: [] }],
    ["movies only", { genres: [genre1, genre2], type: "movie" }], ["series only", { genres: [genre1, genre2], type: "series" }],
    ["a language", { genres: [genre1, genre2], languages: ["hi"] }], ["two languages", { genres: [genre1, genre2], languages: ["hi", "ta"] }],
    ["an unknown language", { genres: [genre1], languages: ["zz"] }], ["category language", { genres: ["Drama"], languages: ["gu"] }],
    ["watched left out", { genres: [genre1, genre2], exclude: watched }], ["small limit", { genres: [genre1, genre2, genre3], limit: 5 }],
    ["limit 0", { genres: [genre1], limit: 0 }], ["big limit", { genres: [genre1, genre2, genre3], limit: 500 }],
    ["everything", { genres: [genre1, genre2], languages: ["hi", "en"], type: "movie", exclude: watched, limit: 12 }],
  ];
  const recommends = R.map(([name, q]) => {
    const query = { genres: q.genres, languages: q.languages ?? [], type: q.type, exclude: q.exclude ?? [], limit: q.limit ?? 20 };
    const ids = recommend(idx, { ...query, exclude: new Set(query.exclude) });
    return { name, ...query, ids };
  });
  if (recommends.filter((r) => r.ids.length > 0).length < 10) throw new Error("too few non-empty recommendations");

  const out = { profile: PROFILE, tables, ids: idx.ids, facets, categoryCounts, browse: browses, recommend: recommends };
  const file = path.join(here, "discover-index.json");
  fs.writeFileSync(file, JSON.stringify(out) + "\n");
  const size = fs.statSync(file).size;
  if (size > 400_000) throw new Error(`discover-index.json is ${size} bytes`);
  console.log(`discover-index.json: ${copies.length} titles, ${browses.length} browse, ${recommends.length} recommend, ${size} bytes`);
}

main().then(() => process.exit(0), (e) => { console.error(e); process.exit(1); });
