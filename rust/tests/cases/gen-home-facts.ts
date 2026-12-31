// Writes rust/tests/cases/home-facts.json and rust/crates/discover/src/home_name_fold.in: what content/homeThemes.ts
// titleFacts (year, rating, votes, dates, TMDB ids), justAdded, newEpisodes, trendingRanks, nameKey
// and byName give for a database of ~150 titles, and what content/home.ts charts() (the vote-based
// trending chart) gives at two fixed dates, all from Node's real functions. The fold table is what
// nameKey makes of every character beyond ASCII (see rust/crates/discover/src/home_facts.rs FOLD).
// Run: node scripts/in-temp.mjs rust/tests/cases/gen-home-facts.ts
import fs from "fs";
import os from "os";
import path from "path";

process.env.JWT_SECRET = "test-secret-for-the-home-facts-cases-only-9876543210";
process.env.SQLITE_DB_PATH = fs.mkdtempSync(path.join(os.tmpdir(), "pc-gen-home-facts-"));
const here = path.dirname(new URL(import.meta.url).pathname.replace(/^\/([A-Za-z]:)/, "$1"));
const src = path.join(here, "..", "..", "src");

const AT = "2026-12-22 10:00:00.000 +00:00";
const DAY = 86_400_000;
const NOW = Date.parse("2026-12-22T12:00:00Z");
const iso = (ms: number) => new Date(ms).toISOString().replace("T", " ").replace("Z", " +00:00");
const day = (ms: number) => new Date(ms).toISOString().slice(0, 10);

// A small fixed-seed generator (mulberry32), so the file is the same every run.
let seed = 0x40e5a;
const rand = () => {
  seed |= 0; seed = (seed + 0x6d2b79f5) | 0;
  let t = Math.imul(seed ^ (seed >>> 15), 1 | seed);
  t = (t + Math.imul(t ^ (t >>> 7), 61 | t)) ^ t;
  return ((t ^ (t >>> 14)) >>> 0) / 4294967296;
};
const pick = <T>(xs: T[]): T => xs[Math.floor(rand() * xs.length)];
const chance = (p: number) => rand() < p;

type Row = Record<string, unknown>;
const rows: Row[] = [];
let enriched = 0;
const add = (r: Row) => rows.push({
  type: "movie", isRepresentative: 1, name: String(r.id), trimmedName: null, originalTitle: null, tmdbId: null, groupKey: null, year: null, premiered: null,
  imdbRating: null, imdbVotes: null, rating: null, ratingCount: null, createdAt: iso(NOW - 400 * DAY), providerAddedAt: null, providerEpisodeAt: null,
  enrichedAt: iso(NOW - 1000 * DAY + (enriched++) * 3_600_000), ...r,
});

// ---- hand-written -------------------------------------------------------------------------------
add({ id: "movie_1", tmdbId: 100, groupKey: "movie:g1", name: "The Night Agent", trimmedName: "Night Agent", originalTitle: "Night Agent", premiered: "2020-05-01", imdbRating: 8.1, imdbVotes: 90000, createdAt: iso(NOW - 300 * DAY) });
add({ id: "movie_1b", tmdbId: 100, isRepresentative: 0, groupKey: "movie:g1b", name: "Night Agent Hindi", year: "2019", imdbRating: 8.3, imdbVotes: 100000, providerAddedAt: Math.floor((NOW - 50 * DAY) / 1000), createdAt: iso(NOW - 200 * DAY) });
add({ id: "movie_2", groupKey: "movie:g2", name: "Plain Two", year: "  2018abc", rating: 7.2, ratingCount: 3000, imdbRating: 0, imdbVotes: 0, providerAddedAt: Math.floor((NOW - 5 * DAY) / 1000) });
add({ id: "movie_2b", isRepresentative: 0, groupKey: "movie:g2", name: "Plain Two Dub", providerAddedAt: Math.floor((NOW - 9 * DAY) / 1000), providerEpisodeAt: Math.floor((NOW - 2 * DAY) / 1000), rating: 9, ratingCount: 99999 });
add({ id: "movie_3", groupKey: "movie:g3", name: "Small Votes", imdbRating: 7, imdbVotes: 5, rating: 9.5, ratingCount: 50000, year: "+1999" });
add({ id: "movie_4", name: "No Group No Tmdb", premiered: "1985-02-03", year: "-2019" });
add({ id: "movie_5", tmdbId: 0, groupKey: "", name: "Zero Tmdb Empty Group", year: "2101" });
add({ id: "series_1", type: "series", tmdbId: 100, groupKey: "series:g1", name: "Night Agent Series", premiered: "2023-03-23", imdbRating: 7.5, imdbVotes: 40000, createdAt: iso(NOW - 2 * DAY) });
add({ id: "series_2", type: "series", tmdbId: 200, groupKey: "series:g2", name: "Long Runner", providerAddedAt: Math.floor((NOW - 400 * DAY) / 1000), providerEpisodeAt: Math.floor((NOW - 3 * DAY) / 1000), premiered: "2010-01-01", imdbRating: 8.8, imdbVotes: 300000 });
add({ id: "series_3", type: "series", tmdbId: 300, groupKey: "series:g3", name: "Old Episodes", providerAddedAt: Math.floor((NOW - 100 * DAY) / 1000), providerEpisodeAt: Math.floor((NOW - 60 * DAY) / 1000) });
add({ id: "series_4", type: "series", tmdbId: 400, groupKey: "series:g4", name: "Fresh Series", providerAddedAt: Math.floor((NOW - 1 * DAY) / 1000), createdAt: iso(NOW - 1 * DAY) });
add({ id: "movie_6", tmdbId: 600, groupKey: "movie:g6", name: "Five Digit", premiered: "20201", year: "1950" });
add({ id: "movie_7", tmdbId: 700, groupKey: "movie:g7", name: "Junk Premiered", premiered: "N/A", year: "2001" });
add({ id: "movie_8", tmdbId: 800, groupKey: "movie:g8", name: "Ça va", trimmedName: "Ca Va", originalTitle: "Ça va", imdbRating: 6, imdbVotes: 10 });
add({ id: "movie_9", tmdbId: 900, groupKey: "movie:g9", name: "Amélie (2001)", trimmedName: "Amelie", imdbRating: 8, imdbVotes: 10 });
add({ id: "movie_10", tmdbId: 1000, groupKey: "movie:g10", name: "Amelie", imdbRating: 8, imdbVotes: 500 }); // same key, more votes: wins
add({ id: "movie_11", tmdbId: 1100, groupKey: "movie:g11", name: "Fast & Furious", imdbRating: 7, imdbVotes: 100 });
add({ id: "movie_12", tmdbId: 1200, groupKey: "movie:g12", name: "Fast and Furious", imdbRating: 7, imdbVotes: 100 }); // a tie: the first stays
add({ id: "series_5", type: "series", tmdbId: 500, groupKey: "series:g5", name: "The Same Name", imdbRating: 7, imdbVotes: 50 });
add({ id: "movie_13", tmdbId: 1300, groupKey: "movie:g13", name: "The Same Name", imdbRating: 7, imdbVotes: 5000 }); // the same name, the other kind
add({ id: "movie_14", tmdbId: 1400, groupKey: "movie:g14", name: "Ａｂｃ ﬁlm İstanbul", originalTitle: "Straße ①②" });
add({ id: "movie_15", tmdbId: 1500, groupKey: "movie:g15", name: "日本語 タイトル", originalTitle: "한국어 Рус" });

// ---- the vote-based chart (fixed dates around NOW) ----------------------------------------------
const chartRow = (id: string, tmdb: number, over: Row = {}) => add({ id, tmdbId: tmdb, groupKey: `${id}:g`, premiered: day(NOW - 10 * DAY), imdbRating: 7, imdbVotes: 100, ...over });
chartRow("movie_c9", 9001, { imdbVotes: 500 });
chartRow("movie_c10", 9002, { imdbVotes: 500 }); // a tie with movie_c9: the id decides
chartRow("movie_c100", 9003, { imdbVotes: 500 });
chartRow("movie_c2", 9004, { imdbVotes: 80, rating: 6, ratingCount: 900 });
chartRow("movie_c3", 9005, { imdbVotes: 5, rating: 6, ratingCount: 20 }); // votes = max of both
chartRow("movie_c4", 9006, { imdbVotes: 19, ratingCount: 19 }); // too few votes
chartRow("movie_c5", 9007, { premiered: day(NOW - 190 * DAY) }); // too old
chartRow("movie_c6", 9008, { premiered: day(NOW + 30 * DAY) }); // not out yet
chartRow("movie_c7", 9009, { premiered: day(NOW + 1 * DAY - 60_000) }); // out tomorrow: counts
chartRow("movie_c8", 9010, { premiered: null });
chartRow("movie_c11", 9011, { premiered: "" });
chartRow("movie_c16", 9016, { premiered: "2026-12-00", imdbVotes: 9000 }); // no day: no date
chartRow("movie_c17", 9017, { premiered: "2026-11-31", imdbVotes: 170 }); // a day the month lacks: the next one's
chartRow("movie_c18", 9018, { premiered: "2026-12", imdbVotes: 180 });
chartRow("movie_c19", 9019, { premiered: "2026", imdbVotes: 9100 }); // January: too old
chartRow("movie_é1", 9020, { imdbVotes: 500 }); // ties with movie_c9, an id beyond ASCII
chartRow("movie_c12", 9012, { premiered: day(NOW - 182 * DAY) });
chartRow("movie_c13", 9013, { premiered: day(NOW - 184 * DAY) });
add({ id: "movie_c14", tmdbId: 9014, groupKey: "c14", premiered: day(NOW - 5 * DAY), imdbVotes: 300, isRepresentative: 0 }); // no representative: out
add({ id: "movie_c15a", tmdbId: 9015, groupKey: "c15a", premiered: day(NOW - 8 * DAY), imdbVotes: 40 });
add({ id: "movie_c15b", tmdbId: 9015, groupKey: "c15b", premiered: day(NOW - 50 * DAY), imdbVotes: 900, isRepresentative: 0 }); // one title, its earliest date and most votes
add({ id: "series_c1", type: "series", tmdbId: 9101, groupKey: "sc1", premiered: day(NOW - 20 * DAY), imdbVotes: 60 });
add({ id: "series_c2", type: "series", tmdbId: 9102, groupKey: "sc2", premiered: day(NOW - 30 * DAY), imdbVotes: 70, ratingCount: 700 });
add({ id: "series_c10", type: "series", tmdbId: 9103, groupKey: "sc10", premiered: day(NOW - 30 * DAY), imdbVotes: 700 });
add({ id: "series_c3", type: "series", tmdbId: 9104, groupKey: "sc3", premiered: day(NOW - 400 * DAY), imdbVotes: 5000 });
add({ id: "series_c4", type: "series", tmdbId: 9100 + 4, groupKey: "sc4", premiered: day(NOW - 3 * DAY), imdbVotes: 10 });
add({ id: "series_c5", type: "series", tmdbId: 9100 + 5, groupKey: "sc5", premiered: day(NOW - 3 * DAY), imdbVotes: 21 });
// A tie in chart votes between a movie and a series does not mix the lists.

// ---- generated ----------------------------------------------------------------------------------
const WORDS = ["Dream", "River", "Night", "Café", "Storm", "Garçon", "Echo", "Mirror", "Harbor", "Falcon", "Silver", "Monsoon", "Étoile", "Shadow"];
for (let i = 0; i < 90; i++) {
  const type = chance(0.3) ? "series" : "movie";
  const tmdb = chance(0.2) ? null : 2000 + Math.floor(rand() * 45);
  const g = `${type}:r${Math.floor(rand() * 60)}`;
  const base = `${pick(WORDS)} ${pick(WORDS)}`;
  add({
    id: `${type}_r${i}`, type, tmdbId: tmdb, groupKey: chance(0.8) ? g : null, isRepresentative: chance(0.85) ? 1 : 0,
    name: chance(0.3) ? `The ${base}` : base, trimmedName: chance(0.5) ? base : null, originalTitle: chance(0.2) ? `${base} (${1990 + i % 30})` : null,
    year: chance(0.5) ? String(1960 + Math.floor(rand() * 70)) : null, premiered: chance(0.6) ? day(NOW - Math.floor(rand() * 20000) * DAY) : null,
    imdbRating: chance(0.5) ? Math.round(rand() * 90) / 10 : null, imdbVotes: chance(0.5) ? Math.floor(rand() * 200000) : null,
    rating: chance(0.5) ? Math.round(rand() * 90) / 10 : null, ratingCount: chance(0.5) ? Math.floor(rand() * 20000) : null,
    createdAt: iso(NOW - Math.floor(rand() * 500) * DAY), providerAddedAt: chance(0.4) ? Math.floor((NOW - Math.floor(rand() * 90) * DAY) / 1000) : null,
    providerEpisodeAt: chance(0.2) ? Math.floor((NOW - Math.floor(rand() * 40) * DAY) / 1000) : null,
  });
}

// What nameKey makes of every character beyond ASCII, kept where it has an ASCII character or is empty.
function writeFoldTable() {
  const lines: string[] = [];
  const esc = (s: string) => [...s].map((c) => {
    const n = c.codePointAt(0)!;
    return n < 0x20 || n > 0x7e || c === '"' || c === "\\" ? `\\u{${n.toString(16)}}` : c;
  }).join("");
  for (let cp = 0x80; cp <= 0x10ffff; cp++) {
    if (cp >= 0xd800 && cp <= 0xdfff) continue;
    const r = String.fromCodePoint(cp).normalize("NFKD").replace(/\p{M}/gu, "").toLowerCase();
    if (r === "" || /[\x00-\x7f]/.test(r)) lines.push(`(0x${cp.toString(16)}, "${esc(r)}"),`);
  }
  fs.writeFileSync(path.join(here, "..", "..", "crates", "discover", "src", "home_name_fold.in"), `&[\n${lines.join("\n")}\n]\n`);
  return lines.length;
}

const NAMES = [
  "The Night Agent", "night agent", "Amélie (2001)", "Fast & Furious", "Fast and Furious", "  --  ", "The ", "the", "The The", "Thé Thé", "(2016)", "Movie (2016) (2017)",
  "Movie (201)", "Movie (20167)", "a&b", "a & b", "&", "Ａｂｃ", "ﬁlm", "İstanbul", "Ǆ", "ǅ", "ǆ", "Straße", "①②③", "Ⅻ", "café", "café",
  "日本語 タイトル", "한국어", "Привет Мир", "Ελληνικά", "ñandú", "Ångström", "K", "ſ", "é", "áb", "（2020） x",
  "＆", "x​y", " nbsp ", "tab\there", "line\nbreak", "😀 emoji", "½ cup", "² power", "™ mark", "Mañana (1999)", "éèêë", "Łódź", "Øre", "Æon Flux", "œuvre",
  "The Night Agent: Part 2", "Spider-Man: Beyond", "Mr. & Mrs. Smith", "Se7en", "2001: A Space Odyssey", "300", "Up", "Ín", "ABC", "abc", "A.B.C.", "Dr. Strangelove", "Léon: The Professional", "Pokémon", "İ",
  "Zoë", "naïve", "façade", "Crème Brûlée", "Баба", "ไทย", "عربي", "हिन्दी", "ẞ", "Ǳ", "Ω ohm", "µ", "À́", "퓌",
];

async function main() {
  const folded = writeFoldTable();
  const { initDB, sequelize } = await import("../../../src/db");
  await initDB();
  const { loadSettings } = await import("../../../src/config/settings");
  await loadSettings();
  const run = (sql: string, replacements: unknown[] = []) => sequelize.query(sql, { replacements });
  const cols = Object.keys(rows[0]);
  for (const r of rows) {
    await run(`INSERT INTO content_meta (${cols.map((c) => `\`${c}\``).join(", ")}, updatedAt) VALUES (${cols.map(() => "?").join(", ")}, ?)`, [...cols.map((c) => r[c] ?? null), AT]);
  }
  Date.now = () => NOW; // the vote-based chart reads the clock
  const { getDiscoverIndex } = await import("../../../src/content/discoverIndex");
  const { titleFacts, justAdded, newEpisodes, trendingRanks, nameKey } = await import("../../../src/content/homeThemes");
  const { charts } = await import("../../../src/content/home");
  const { markHomeStale } = await import("../../../src/content/home");
  const idx = await getDiscoverIndex();
  const facts = await titleFacts(idx, 0);
  const n = idx.ids.length;

  const inf = (xs: ArrayLike<number>) => Array.from(xs, (v) => (v === Infinity ? null : v));
  const byTmdb: Record<string, number> = {};
  for (const [k, v] of facts.byTmdb) byTmdb[k] = v;
  const okOf = (mod: number, not: number) => (r: number) => r % mod !== not;

  const justAddedCases = [NOW, NOW - 20 * DAY, NOW + 40 * DAY, NOW - 100 * DAY].flatMap((now) => [okOf(5, 2), okOf(1, 99), okOf(2, 0)].map((ok, i) => ({
    now, ok: { mod: [5, 1, 2][i], not: [2, 99, 0][i] }, ranks: justAdded(idx, facts, ok, now),
  })));
  const latestRanks = [...Array(n).keys()].filter((r) => facts.providerLatest[r] > 0);
  const watchedOf = (shift: number) => latestRanks.map((r, i) => [r, facts.providerLatest[r] + (i % 3 === 0 ? -shift : shift) * DAY]);
  const newEpisodeCases = [NOW, NOW - 20 * DAY, NOW + 40 * DAY].flatMap((now) => [0, 1, 5].map((shift) => {
    const watched = watchedOf(shift);
    return { now, ok: { mod: 7, not: 3 }, watched, ranks: newEpisodes(facts, watched.map(([rank, at]) => ({ rank, at })), okOf(7, 3), now) };
  }));
  const tmdbOf = (kind: string) => Object.keys(byTmdb).filter((k) => k.startsWith(`${kind}:`)).map((k) => Number(k.split(":")[1]));
  const trendIds = { movie: [...tmdbOf("movie").slice(0, 12), 999999, tmdbOf("movie")[0], 42], series: [31337, ...tmdbOf("series")] };
  const trendingCases = (["all", "movie", "series"] as const).flatMap((want) => [okOf(1, 99), okOf(3, 1)].map((ok, i) => ({
    want, ok: { mod: [1, 3][i], not: [99, 1][i] }, movie: trendIds.movie, series: trendIds.series, ranks: trendingRanks(facts, trendIds, want, ok),
  })));
  const nameKeys = NAMES.map((s) => [s, nameKey(s)]);
  const wantedNames: [string, string][] = [["movie", "The Night Agent"], ["movie", "night agent"], ["movie", "Amelie"], ["movie", "Amélie"], ["movie", "Fast and Furious"], ["movie", "fast & furious"],
    ["series", "Same Name"], ["movie", "Same Name"], ["movie", "Ca va"], ["movie", "Ça va"], ["movie", "Abc film Istanbul"], ["movie", "Strasse"], ["movie", "nope nope"], ["series", "Night Agent Series"],
    ["movie", "Plain Two"], ["movie", ""], ["movie", "日本語 タイトル"], ["series", "Dream River"], ["movie", "Café Echo"]];
  const byName = wantedNames.map(([kind, name]) => [kind, name, facts.byName.get(`${kind}|${nameKey(name)}`) ?? null]);

  const voteCharts = [];
  for (const now of [NOW, NOW + 100 * DAY]) {
    Date.now = () => now;
    markHomeStale();
    const c = await charts();
    voteCharts.push({ now, movie: c.trending.movie.map((id) => id), series: c.trending.series.map((id) => id) });
  }
  Date.now = () => NOW;
  if (!voteCharts[0].movie.length || !voteCharts[0].series.length) throw new Error("empty vote chart");
  if (justAddedCases.every((c) => c.ranks.length === 0) || newEpisodeCases.every((c) => c.ranks.length === 0)) throw new Error("empty row cases");
  if (!byName.some((b) => b[2] !== null) || !byName.some((b) => b[2] === null)) throw new Error("byName cases");

  const meta = (await sequelize.query("SELECT * FROM content_meta ORDER BY rowid"))[0] as Row[];
  const keep = new Set([...cols, "createdAt", "updatedAt"]);
  const tables = { content_meta: meta.map((r) => Object.fromEntries(Object.entries(r).filter(([k]) => keep.has(k)))) };
  const out = {
    tables, ids: idx.ids,
    facts: { year: Array.from(facts.year), rating: Array.from(facts.rating), votes: Array.from(facts.votes), added: inf(facts.added), providerAdded: Array.from(facts.providerAdded), providerLatest: Array.from(facts.providerLatest), byTmdb, newSince: Number.isFinite(facts.newSince) ? facts.newSince : null },
    justAdded: justAddedCases, newEpisodes: newEpisodeCases, trending: trendingCases, nameKeys, byName, voteCharts,
  };
  const file = path.join(here, "home-facts.json");
  fs.writeFileSync(file, JSON.stringify(out) + "\n");
  const size = fs.statSync(file).size;
  if (size > 400_000) throw new Error(`home-facts.json is ${size} bytes`);
  console.log(`home-facts.json: ${n} titles, ${size} bytes; fold table ${folded} characters; ${justAddedCases.length + newEpisodeCases.length + trendingCases.length} row cases, ${nameKeys.length} name keys, ${byName.length} byName, ${voteCharts.length} vote charts`);
}

void src;
main().then(() => process.exit(0), (e) => { console.error(e); process.exit(1); });
