// Writes rust/tests/cases/home-themes.json and rust/crates/base/src/home_names.rs from Node's own code:
//   - rng: 200 seeds x their first 20 draws (as the integers the draws are multiples of, 2^-32), taken
//     from the text of the real `rng` in src/content/homeThemes.ts (private there, so it is compiled
//     from its own source; `shuffled`, which is exported, is checked against it) ; shuffled lists
//   - day number and year from the real dayNumber (and Date#getFullYear) for a given time and time zone
//   - dailyThemes (the real function) over a generated catalog of ~600 titles, 60 calls
//   - viewerCountries (the real function) for 30 inputs
//   - chartsFor (the real function) after fake fetches filled its lists, asked with every fetch throwing
//   - the language names (Intl.DisplayNames) Rust may use: home_names.rs
// Run: node scripts/in-temp.mjs rust/tests/cases/gen-home-themes.ts
import fs from "fs";
import os from "os";
import path from "path";
import { createRequire } from "module";
import { Readable } from "stream";

process.env.JWT_SECRET = "test-secret-for-the-home-themes-cases-only-9876543210";
process.env.SQLITE_DB_PATH = fs.mkdtempSync(path.join(os.tmpdir(), "pc-gen-home-themes-"));
const here = path.dirname(new URL(import.meta.url).pathname.replace(/^\/([A-Za-z]:)/, "$1"));
const root = path.join(here, "..", "..", "..");

// A small fixed-seed generator (mulberry32), so the file is the same every run.
let gseed = 0x70e5eed;
const rand = () => {
  gseed |= 0; gseed = (gseed + 0x6d2b79f5) | 0;
  let t = Math.imul(gseed ^ (gseed >>> 15), 1 | gseed);
  t = (t + Math.imul(t ^ (t >>> 7), 61 | t)) ^ t;
  return ((t ^ (t >>> 14)) >>> 0) / 4294967296;
};
const int = (n: number) => Math.floor(rand() * n);
const pick = <T>(xs: T[]): T => xs[int(xs.length)];
const chance = (p: number) => rand() < p;
const some = <T>(xs: T[], n: number): T[] => { const out: T[] = []; for (let i = 0; i < n; i++) { const x = pick(xs); if (chance(0.9) && out.includes(x)) continue; out.push(x); } return out; };

// ---- the clock: a Date that tells what the case says --------------------------------------------
const RealDate = Date;
const fake = { now: 0, tz: 0 };
class FakeDate extends RealDate {
  constructor(...a: any[]) { if (a.length === 0) super(fake.now); else super(...(a as [any])); }
  static now() { return fake.now; }
  getTimezoneOffset() { return fake.tz; }
  getFullYear() { return new RealDate(this.getTime() - fake.tz * 60_000).getUTCFullYear(); }
}
function at<T>(now: number, tz: number, f: () => T): T {
  fake.now = now; fake.tz = tz;
  (globalThis as any).Date = FakeDate;
  try { return f(); } finally { (globalThis as any).Date = RealDate; }
}

const U = (s: string) => s; // marks seed texts
const T0 = RealDate.UTC(2026, 11, 22, 10, 0, 0);
const HOUR = 3_600_000;
const DAY = 86_400_000;

async function main() {
  const { initDB } = await import("../../../src/db");
  await initDB();
  const { loadSettings, saveSetting } = await import("../../../src/config/settings");
  await loadSettings();
  const themes = await import("../../../src/content/homeThemes");

  // ---- rng: the real source text, compiled -----------------------------------------------------
  const src = fs.readFileSync(path.join(root, "src", "content", "homeThemes.ts"), "utf8");
  const m = /function rng\(seedText: string\): \(\) => number \{[\s\S]*?\n\}\n/.exec(src);
  if (!m) throw new Error("rng not found in homeThemes.ts");
  const rngSource = m[0].replace("(seedText: string): () => number", "(seedText)");
  const rng: (s: string) => () => number = new Function(`${rngSource}\nreturn rng;`)();

  const SEEDS: string[] = ["", "a", "0", "seed", "Seed", "1:2:20000:all", "1:2:20000:movie", "1:2:20000:series", "1:2:20000:all:charts", "12:3:20810:series:charts",
    "café", "naïve", "中文", "नमस्ते", "😀", "a😀b", "🇮🇳", "ß", "İ", "K",
    "x".repeat(300), " ", "\n", "\t0"];
  while (SEEDS.length < 200) SEEDS.push(`${int(40)}:${int(5)}:${19000 + int(2500)}:${pick(["all", "movie", "series"])}${chance(0.3) ? ":charts" : ""}`);
  const rngCases = SEEDS.map((seed) => {
    const r = rng(seed);
    return { seed, draws: Array.from({ length: 20 }, () => r() * 4294967296) };
  });
  for (const c of rngCases) for (const d of c.draws) if (!Number.isInteger(d)) throw new Error("draw is not a multiple of 2^-32");

  // shuffled: the real function, and the compiled rng agree with it.
  const shuffles = Array.from({ length: 60 }, (_, i) => {
    const seed = rngCases[i * 3].seed;
    const list = Array.from({ length: i % 31 }, (_, k) => k * 3 + int(3));
    const out = themes.shuffled(list, seed);
    const r = rng(seed), mine = [...list];
    for (let k = mine.length - 1; k > 0; k--) { const j = Math.floor(r() * (k + 1)); [mine[k], mine[j]] = [mine[j], mine[k]]; }
    if (JSON.stringify(mine) !== JSON.stringify(out)) throw new Error("compiled rng and shuffled differ");
    return { seed, list, out };
  });
  // shuffled with strings, too.
  const wordShuffles = [0, 1, 2, 7, 12].map((n, i) => {
    const list = Array.from({ length: n }, (_, k) => `title ${k}`);
    return { seed: `w${i}:café`, list, out: themes.shuffled(list, `w${i}:café`) };
  });

  // ---- day number and year ---------------------------------------------------------------------
  const TZS = [0, 330, -330, 60, -60, 300, 480, -540, 720, -720, 840, -840, 210, -570];
  const dayCases: { now: number; tz: number; day: number; year: number }[] = [];
  const edges = [0, 1, DAY - 1, DAY, RealDate.UTC(2026, 11, 31, 23, 30), RealDate.UTC(2027, 0, 1, 0, 0), RealDate.UTC(2027, 0, 1, 0, 1), RealDate.UTC(2024, 1, 29, 12), RealDate.UTC(2100, 0, 1)];
  for (const now of edges) for (const tz of [0, -60, 60, 330]) dayCases.push({ now, tz, ...at(now, tz, () => ({ day: themes.dayNumber(), year: new Date().getFullYear() })) });
  for (let i = 0; i < 20; i++) { const now = RealDate.UTC(1980, 0, 1) + int(70 * 365) * DAY + int(DAY); const tz = pick(TZS); dayCases.push({ now, tz, ...at(now, tz, () => ({ day: themes.dayNumber(), year: new Date().getFullYear() })) }); }

  // ---- a catalog of ~600 titles ------------------------------------------------------------------
  const GENRES = ["Drama", "Action", "Comedy", "Horror", "Thriller", "Romance", "Sci-Fi", "Documentary", "Family", "Crime", "Animation", "Fantasy", "Mystery", "Western"];
  const LANGS = ["en", "hi", "ta", "ko", "fr", "ja", "es", "de", "pt", "zz", "fil", "xx"];
  const N = 600;
  const type = new Int8Array(N), lang = new Int16Array(N), year = new Int16Array(N), rating = new Float32Array(N), votes = new Int32Array(N);
  const tenths: number[] = [];
  const postings = new Map<string, number[]>(GENRES.map((g) => [g, []]));
  for (let r = 0; r < N; r++) {
    type[r] = chance(0.3) ? 2 : 1;
    lang[r] = chance(0.12) ? -1 : (chance(0.5) ? int(2) : chance(0.9) ? int(9) : 9 + int(3));
    year[r] = chance(0.08) ? 0 : chance(0.3) ? 1940 + int(60) : 2000 + int(27);
    const tn = chance(0.1) ? 0 : 30 + int(66);
    tenths.push(tn);
    rating[r] = tn / 10;
    votes[r] = chance(0.05) ? 0 : Math.floor(Math.exp(rand() * Math.log(2_000_000)));
    for (const g of some(GENRES.slice(0, 13), 1 + int(3))) { const p = postings.get(g)!; if (p[p.length - 1] !== r) p.push(r); }
  }
  // Make some rows tie on rating and votes, to see the sort is stable.
  for (let r = 0; r < N; r += 17) { rating[r] = 8; tenths[r] = 80; votes[r] = 120_000; }
  const idx = { ids: { length: N }, type, lang, langs: LANGS, postings: { genre: new Map([...postings].map(([g, v]) => [g, Int32Array.from(v)])) } } as any;
  const facts = { year, rating, votes } as any;
  const catalog = {
    type: Array.from(type), lang: Array.from(lang), langs: LANGS, year: Array.from(year), tenths, votes: Array.from(votes),
    genres: Object.fromEntries(GENRES.map((g) => [g, postings.get(g)])),
  };

  // ---- dailyThemes ---------------------------------------------------------------------------------
  const COUNTS = [0, 1, 2, 3, 4, 4, 5, 6];
  const MINROWS = [1, 2, 3, 5, 8, 12, 20, 40, 80, 400];
  const themeCases: any[] = [];
  const nameless = new Set<string>();
  for (let i = 0; i < 60; i++) {
    const day = 20_000 + int(1500);
    const nowYear = pick([2026, 2026, 2026, 2027, 2028, 2025]);
    const now = RealDate.UTC(nowYear, int(12), 1 + int(28), int(24));
    const tz = pick(TZS);
    const genres = chance(0.2) ? [] : some([...GENRES, "Nonexistent"], 1 + int(5));
    const langs = chance(0.2) ? [] : some([...Array(LANGS.length).keys()], 1 + int(3));
    if (i % 9 === 3) langs.unshift(10); // "fil": a name Rust may not have
    const catalogGenres = chance(0.1) ? [] : some([...GENRES, "Nonexistent"], 4 + int(10));
    const args = {
      seed: `${int(30)}:${int(4)}:${day}:${pick(["all", "movie", "series"])}`,
      genres, langs: langs.map((l) => LANGS[l]), catalogGenres, count: pick(COUNTS), minRow: pick(MINROWS),
      want: int(3), hideMod: pick([0, 0, 2, 3, 5, 7, 11]), hideRem: 0,
    };
    args.hideRem = args.hideMod ? int(args.hideMod) : 0;
    const ok = (r: number) => (args.want === 0 || type[r] === args.want) && !(args.hideMod && r % args.hideMod === args.hideRem);
    const out = at(now, tz, () => themes.dailyThemes({ idx, facts, ok, seed: args.seed, genres, langs, catalogGenres, count: args.count, minRow: args.minRow }));
    const needsName = out.some((t) => t.key.startsWith("theme:lang:") && !/^[a-z]{2}$/.test(t.key.slice(11)));
    themeCases.push({ ...args, langIdx: langs, now, tz, themes: out, needsName });
    if (needsName) nameless.add(String(i));
  }
  const withLang = themeCases.filter((c) => c.themes.some((t: any) => t.key.startsWith("theme:lang:"))).length;
  const withAll = themeCases.filter((c) => c.themes.some((t: any) => t.key === "theme:alltime")).length;
  const full = themeCases.filter((c) => c.themes.length === 4).length;
  console.log(`themes: ${themeCases.length} cases, ${withLang} with a language row, ${withAll} all-time, ${full} with 4 rows, ${nameless.size} needing a name Rust lacks`);

  // ---- viewerCountries ------------------------------------------------------------------------------
  const W = (...xs: [string, number][]) => xs.map(([code, weight]) => ({ code, weight }));
  const countryInputs: { chart: string; weights: { code: string; weight: number }[] }[] = [
    { chart: "US", weights: [] },
    { chart: "", weights: [] },
    { chart: "us", weights: W(["en", 5]) },
    { chart: "IN", weights: W(["en", 5], ["hi", 2]) },
    { chart: "US", weights: W(["en", 5], ["hi", 2]) },
    { chart: "US", weights: W(["en", 5], ["hi", 1]) },
    { chart: "US", weights: W(["en", 3], ["hi", 1]) },
    { chart: "US", weights: W(["hi", 3], ["ta", 3], ["en", 2]) },
    { chart: "GB", weights: W(["hi", 1], ["ko", 1]) },
    { chart: "GB", weights: W(["ko", 1], ["hi", 1]) },
    { chart: "US", weights: W(["ko", 4], ["ja", 3], ["fr", 3]) },
    { chart: "de", weights: W(["xx", 2], ["", 1]) },
    { chart: "US", weights: W(["HI", 2], ["Hi", 2], ["hI", 1]) },
    { chart: "US", weights: W(["zh", 1], ["cn", 1]) },
    { chart: "US", weights: W(["pt", 0.5], ["es", 0.25]) },
    { chart: "US", weights: W(["pt", 0.2], ["es", 0.1], ["en", 0.1]) },
    { chart: "AE", weights: W(["ar", 1], ["en", 3]) },
    { chart: "US", weights: W(["en", 0]) },
    { chart: "US", weights: W(["en", 0], ["hi", 0]) },
    { chart: "US", weights: W(["tl", 7], ["id", 7], ["ms", 7]) },
    { chart: "FR", weights: W(["fr", 1], ["fr", 1], ["de", 1]) },
    { chart: "US", weights: W(["he", 1], ["el", 1], ["cs", 1], ["hu", 1]) },
    { chart: "CA", weights: W(["en", 1], ["es", 1], ["it", 1], ["no", 1], ["nb", 1]) },
    { chart: "US", weights: W(["K", 2], ["ko", 1]) }, // Kelvin sign: lower-cases to "k"
    { chart: "US", weights: W(["İ", 2], ["ko", 1]) },
    { chart: "ß", weights: W(["en", 1]) }, // upper-cases to "SS": Rust leaves it
    { chart: "in", weights: [] },
    { chart: "I", weights: W(["xx", 1]) },
    { chart: "US", weights: W(["ur", 3], ["bn", 2], ["pa", 1], ["gu", 1], ["or", 1], ["as", 1]) },
    { chart: "US", weights: W(["ru", 2], ["uk", 2], ["pl", 1], ["nl", 1], ["sv", 1], ["da", 1]) },
  ];
  const countryCases = [];
  for (const c of countryInputs) {
    await saveSetting("chartCountry", c.chart);
    const { viewerCountries } = await import("../../../src/content/homeCharts");
    countryCases.push({ ...c, out: viewerCountries(c.weights) });
  }
  await saveSetting("chartCountry", "US");

  // ---- chartsFor -------------------------------------------------------------------------------------
  await saveSetting("tmdbToken", "stub-token-for-the-fake-fetches");
  // The CJS build: the one the server modules load (a dynamic import gives another copy).
  const axios = createRequire(import.meta.url)("axios");
  const realGet = axios.get;
  const NF_COUNTRIES = ["US", "IN", "GB", "AE", "NL", "PH", "KR", "DE", "FR"];
  const NF_ONLY = ["JP"]; // in Netflix's file, no TMDB data
  const TMDB_COUNTRIES = ["US", "IN", "GB", "AE", "NL", "PH", "KR", "DE", "FR", "ZZ", "BR"];
  const providerNames = ["Netflix", "Prime Video", "Disney+", "Hotstar", "Apple TV+"];
  const idsFor = (seed: string, n: number) => Array.from({ length: n }, (_, k) => 100 + ((seed.length * 7919 + k * 31 + seed.charCodeAt(0) * 13) % 9000));
  function tsv(): string {
    const lines = ["country_iso2\tcountry_name\tweek\tcategory\tshow_title\tseason_title\tcumulative_weeks_in_top_10"];
    for (const c of [...NF_COUNTRIES, ...NF_ONLY]) for (const w of ["2026-12-14", "2026-12-07", "2026-11-30"]) for (let k = 0; k < 4; k++) lines.push(`${c.toLowerCase()}\tName\t${w}\t${k % 2 ? "TV (Non-English)" : "Films (English)"}\tShow ${c} ${w.slice(5)} ${k}\t\t1`);
    return lines.join("\n") + "\n";
  }
  const FIXTURE = (url: string): any => {
    const u = new URL(url);
    const q = u.searchParams;
    const page = Number(q.get("page") || 1);
    const region = (q.get("region") || q.get("watch_region") || "").toUpperCase();
    if (u.pathname.endsWith("/tv/on_the_air")) return { results: idsFor("air", 8).slice((page - 1) * 3).slice(0, 3).map((id) => ({ id })), total_pages: 3 };
    if (!TMDB_COUNTRIES.includes(region)) throw new Error("no such region");
    if (u.pathname.endsWith("/movie/now_playing")) return region === "ZZ" ? { results: [], total_pages: 1 } : { results: idsFor("np" + region, 9).slice((page - 1) * 3).slice(0, 3).map((id) => ({ id })), total_pages: 3 };
    if (u.pathname.endsWith("/watch/providers/movie")) {
      if (region === "ZZ") return { results: [] };
      if (region === "BR") throw new Error("providers down");
      return { results: providerNames.map((name, i) => ({ provider_id: 10 + i, provider_name: name, display_priorities: { [region]: (i * 7 + region.length) % 5 } })) };
    }
    if (u.pathname.includes("/discover/")) {
      const kind = u.pathname.includes("/movie") ? "m" : "t";
      const p = q.get("with_watch_providers")!;
      const n = kind === "m" ? 5 : 3 + (region.charCodeAt(0) % 3);
      return { results: idsFor(kind + p + region, n).slice((page - 1) * 3).slice(0, 3).map((id) => ({ id })), total_pages: 2 };
    }
    throw new Error("unexpected " + url);
  };
  (axios as any).get = async (url: string) => {
    if (url.includes("netflix.com")) return { data: Readable.from([tsv()]) };
    return { data: FIXTURE(url) };
  };
  const throwing = async (url: string) => { throw new Error("no fetching in a recorded call: " + url); };
  const pause = () => new Promise<void>((r) => setTimeout(r, 60));
  const NF_TTL = 24 * HOUR, TMDB_TTL = 12 * HOUR;

  interface Round { at: number; countries: string[] }
  interface Q { rounds: Round[]; query: Round }
  const SCHEDULE: Q[] = [];
  const mk = (rounds: [number, string[]][], query: [number, string[]]) => SCHEDULE.push({ rounds: rounds.map(([a, c]) => ({ at: T0 + a, countries: c })), query: { at: T0 + query[0], countries: query[1] } });
  mk([[0, ["US"]]], [HOUR, ["US"]]);
  mk([[0, ["US"]]], [HOUR, ["IN"]]); // a country never asked: missing
  mk([[0, ["US", "IN"]]], [2 * HOUR, ["US", "IN"]]);
  mk([[0, ["IN", "US"]]], [2 * HOUR, ["US", "IN"]]);
  mk([[0, ["GB"]]], [TMDB_TTL - 1, ["GB"]]);
  mk([[0, ["GB"]]], [TMDB_TTL, ["GB"]]); // exactly at the TTL: past it
  mk([[0, ["GB"]]], [TMDB_TTL + HOUR, ["GB"]]);
  mk([[0, ["GB"]]], [NF_TTL - 1, ["GB"]]);
  mk([[0, ["AE"]]], [NF_TTL + 1, ["AE"]]);
  mk([[0, ["AE", "NL"]]], [3 * HOUR, ["AE", "NL"]]);
  mk([[0, ["PH"]]], [3 * HOUR, ["PH"]]);
  mk([[0, ["KR", "DE"]]], [3 * HOUR, ["DE", "KR"]]);
  mk([[0, ["ZZ"]]], [HOUR, ["ZZ"]]); // a country TMDB has nothing for: loaded, no lists
  mk([[0, ["BR"]]], [HOUR, ["BR"]]); // providers down: cinema only
  mk([[0, ["JP"]]], [HOUR, ["JP"]]); // Netflix has it, TMDB's lists have nothing
  mk([[0, ["FR"]]], [HOUR, ["FR", "US"]]); // one of two missing
  mk([[0, ["US"]], [11 * HOUR, ["IN"]]], [11 * HOUR + HOUR, ["US", "IN"]]); // US is past 12 h, IN is fresh
  mk([[0, ["US"]], [11 * HOUR, ["IN"]]], [12 * HOUR + 1, ["IN"]]);
  mk([[0, ["US"]], [11 * HOUR, ["IN"]]], [13 * HOUR, ["IN"]]);
  mk([[0, ["US"]], [13 * HOUR, ["IN"]]], [14 * HOUR, ["IN"]]); // the second round refreshed the on-air list (and US) too
  mk([[0, ["US"]], [13 * HOUR, ["IN"]]], [14 * HOUR, ["US"]]);
  mk([[0, ["US"]], [25 * HOUR, ["IN"]]], [26 * HOUR, ["IN", "US"]]); // Netflix refreshed at 25 h
  mk([[0, ["US", "IN", "GB"]]], [0, []]); // no country: on-air only
  mk([[0, []]], [HOUR, []]);
  mk([[0, ["DE"]]], [HOUR, ["DE", "DE"]]); // a country twice
  mk([[0, ["US", "KR"]], [HOUR, ["NL", "PH"]], [2 * HOUR, ["AE"]]], [3 * HOUR, ["KR", "PH", "AE", "NL", "US"]]);
  mk([[0, ["GB"]]], [HOUR, ["gb"]]); // lower case is another key
  mk([[0, ["US"]]], [HOUR + 5, ["US"]]);
  mk([[0, ["IN"]]], [0, ["IN"]]);

  const chartCases: any[] = [];
  let loadN = 0;
  for (const q of SCHEDULE) {
    const mod = await import(`../../../src/content/homeCharts.ts?case=${loadN++}`);
    // What Node holds, from the times of the rounds (a list is fetched at the first ask and again at the first ask past its TTL).
    let nfAt = 0, airAt = 0;
    const cAt = new Map<string, number>();
    const seen = new Map<string, any[]>(); // country -> its lists as the rounds left them
    let onAirList: any = null;
    const online: any = { netflix: null, countries: {}, onAir: null };
    axios.get = (async (url: string) => (url.includes("netflix.com") ? { data: Readable.from([tsv()]) } : { data: FIXTURE(url) })) as any;
    for (const r of q.rounds) {
      if (r.at - nfAt >= NF_TTL) nfAt = r.at;
      if (r.at - airAt >= TMDB_TTL) airAt = r.at;
      for (const c of r.countries) if (r.at - (cAt.get(c) ?? 0) >= TMDB_TTL) cAt.set(c, r.at);
      // The clock stays fake while the fake fetches finish: they stamp their lists with Date.now().
      fake.now = r.at; fake.tz = 0;
      (globalThis as any).Date = FakeDate;
      try {
        mod.chartsFor(r.countries);
        await pause();
        // Everything these countries need is fresh now: what they hold is what a call shows.
        for (const c of r.countries) seen.set(c, mod.chartsFor([c]));
        onAirList = (mod.chartsFor([]) as any[]).find((x) => x.key === "onair") ?? null;
      } finally { (globalThis as any).Date = RealDate; }
    }
    const known = [...cAt.keys()];
    // What Node holds (infra/homeOnline.ts sends chartsState(); here it is built from the lists the rounds saw).
    if (nfAt) {
      const map: Record<string, any> = {};
      for (const c of known) { const l = seen.get(c)!.find((x) => x.key === `netflix:${c}`); if (l) map[c] = l; }
      online.netflix = { at: nfAt, lists: map };
    }
    for (const c of known) online.countries[c] = { at: cAt.get(c), lists: seen.get(c)!.filter((x) => !x.key.startsWith("netflix:") && x.key !== "onair") };
    if (airAt) online.onAir = { at: airAt, list: onAirList };
    // Now the recorded call, with every fetch throwing.
    axios.get = throwing as any;
    const node = at(q.query.at, 0, () => mod.chartsFor(q.query.countries));
    const fresh = nfAt !== 0 && q.query.at - nfAt < NF_TTL && airAt !== 0 && q.query.at - airAt < TMDB_TTL
      && q.query.countries.every((c) => cAt.has(c) && q.query.at - cAt.get(c)! < TMDB_TTL);
    chartCases.push({ asked: q.query.countries, now: q.query.at, online, node, expect: fresh ? node : null });
    await pause();
  }
  axios.get = realGet;
  const answered = chartCases.filter((c) => c.expect).length;
  console.log(`charts: ${chartCases.length} cases, ${answered} answered, ${chartCases.length - answered} left to Node`);
  if (!answered || answered === chartCases.length) throw new Error("charts cases need both answered and left-to-Node cases");

  // ---- language names ----------------------------------------------------------------------------------
  const names = new Intl.DisplayNames(["en"], { type: "language" });
  const table: [string, string][] = [];
  for (let a = 97; a <= 122; a++) for (let b = 97; b <= 122; b++) {
    const code = String.fromCharCode(a, b);
    let name = code;
    try { const n = names.of(code); name = n && n.toLowerCase() !== code.toLowerCase() ? n : code; } catch { name = code; }
    table.push([code, name]);
  }
  const lit = (s: string) => `"${[...s].map((ch) => (ch === "\\" || ch === '"' ? "\\" + ch : ch.codePointAt(0)! < 0x20 || ch.codePointAt(0)! === 0x7f ? `\\u{${ch.codePointAt(0)!.toString(16)}}` : ch)).join("")}"`;
  const rs = [
    "//! Generated by rust/tests/cases/gen-home-themes.ts from Node's Intl.DisplayNames(['en'], { type: 'language' }), as",
    "//! homeThemes.ts `languageName` gives it (the code itself when there is no name). Do not edit by hand.",
    "",
    "/// Every two-letter lower-case code, sorted.",
    "pub const LANGUAGE_NAMES: &[(&str, &str)] = &[",
    ...table.map(([c, n]) => `    (${lit(c)}, ${lit(n)}),`),
    "];",
    "",
  ].join("\n");
  fs.writeFileSync(path.join(root, "rust", "crates", "base", "src", "home_names.rs"), rs);

  const json = { rng: rngCases, shuffles, wordShuffles, days: dayCases, catalog, themes: themeCases, countries: countryCases, charts: chartCases };
  const text = JSON.stringify(json) + "\n";
  console.log(`home-themes.json: ${(text.length / 1024).toFixed(0)} KB`);
  if (text.length > 400_000) throw new Error("the cases file is over 400 KB");
  fs.writeFileSync(path.join(here, "home-themes.json"), text);
  void U;
}

main().then(() => process.exit(0), (e) => { console.error(e); process.exit(1); });
