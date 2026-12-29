// Writes rust/tests/cases/match-rules.json, match-picks.json, match-imdb.json and match-meta.json: what Node's functions give for
// invented titles and invented TMDB and IMDb answers (nothing here comes from a real catalog):
//   - metaEnrichment.ts groupKeyFor, naturalGroupKeyFor, displayNameOf, foldKeyPunctuation (with
//     and without the admin's merges, titleMerges.ts resolveMerges),
//   - tmdb.ts tmdbQueries, titleYearOf, pickResult and fetchMovieMeta/fetchTVMeta (TMDB replaced
//     by a stand-in for axios: the searches asked, their answers, the title chosen),
//   - tmdb.ts buildMeta (through fetchMetaByTmdbId), genderOf, fetchPerson, fetchTvSeasonCount,
//     countryLabel, and what enrichLocalTitle stores of a TMDB answer,
//   - imdbIndex.ts imdbKey, personHash, onlyTagsLeft, matchImdb, nameFits, peopleEvidence,
//     yearDecides, imdbTitleYears over an imdb.db of invented titles (dumped as its tables).
// rust/crates/titles/src/match_rules.rs, tmdb_meta.rs and imdb_match.rs must give the same.
// With MATCH_RULES_TABLES=<file> it also writes the two tables the Rust code holds (the region
// names and the character folding of imdbKey), to be pasted between their markers.
// Run: node scripts/in-temp.mjs rust/tests/cases/gen-match-rules.ts
import fs from "fs";
import os from "os";
import path from "path";
import { createRequire } from "module";

process.env.JWT_SECRET = "test-secret-for-the-match-rules-cases-only-9876543210";
process.env.SQLITE_DB_PATH = fs.mkdtempSync(path.join(os.tmpdir(), "pc-gen-match-rules-"));
const here = path.dirname(new URL(import.meta.url).pathname.replace(/^\/([A-Za-z]:)/, "$1"));

// A small fixed-seed generator (mulberry32), so the files are the same every run.
let seed = 0x6d617463;
const rand = () => {
  seed |= 0; seed = (seed + 0x6d2b79f5) | 0;
  let t = Math.imul(seed ^ (seed >>> 15), 1 | seed);
  t = (t + Math.imul(t ^ (t >>> 7), 61 | t)) ^ t;
  return ((t ^ (t >>> 14)) >>> 0) / 4294967296;
};
const int = (n: number) => Math.floor(rand() * n);
const pick = <T>(xs: T[]): T => xs[int(xs.length)];
const chance = (p: number) => rand() < p;
const clone = <T>(x: T): T => JSON.parse(JSON.stringify(x));

// ── invented names ──────────────────────────────────────────────────────────────────────────
const A = ["Glass", "Orchard", "Maple", "Harbor", "Lunar", "River", "Night", "Echo", "Silver", "Fox", "Queen", "Garden", "Stone", "Wind", "Tide", "Ember", "Copper", "Willow", "Summit", "Lantern"];
const B = ["Heist", "Road", "House", "Season", "Story", "Code", "Line", "Run", "Gate", "Song"];
const randomTitle = () => {
  const words = Array.from({ length: 1 + int(3) }, () => pick(chance(0.7) ? A : B));
  return (chance(0.2) ? "The " : "") + words.join(" ");
};
const SUFFIX = ["", "", "", " HD", " 4K", " - Hindi", " (2019)", " 2018", " S02", " : Season 3", " Season 2 To Current", " - Tamil Dub", " Part 2", ": The Return", " – Eng Sub", " [2020]", " 2049", " Season13 TO Current", " : Season : 47 & 48"];
const CHANNEL = ["", "", "", "", "Zee5 : ", "Star Plus | ", "Hotstar: ", "Colors : "];

const HAND = [
  "The 100", "1883", "1899", "2012", "300", "1917", "Blade Runner 2049", "Death Race 2000", "Dune (1984)", "Dune (2021)", "Dune", "Dune Part One",
  "Wonder Woman 1984", "Kim's Convenience 2016", "Kims Convenience", "Don’t Look Up", "Don't Look Up", "Don�t Look Up", "Golmaal - Fun Unlimited",
  "Golmaal – Fun Unlimited", "Golmaal: Fun Unlimited", "Hello! World?", "Mr. & Mrs. Smith", "A.B.C.", "Lost: Season 2", "Lost : Season 2 To Current", "Lost S02",
  "Mylanchi S07", "Asianet : Mylanchi S07", "The Simpsons : Season 1 to 10", "Show Name Season 3 2019", "Season 2", "S01", "Show S1 & S2", "Show Season 1 - 4",
  "Show Seasons 1, 2 and 3", "Show Season 2+", "Show Season 5 (2020)", "Naseeb -1997", "Fire_1996", "Stereo HD 2023", "Season 1. Pushpa Impossible",
  "Jack Carr Investigates: Carlos the Jackal", "Diners, Drive-Ins and Dives : Season 40 To Current", "The Yorkshire Vet : Season13 TO Current",
  "The Fifth Estate : Season : 47 & 48", "Love in the Season", "Season", "Seasons 2", "Amélie", "Café Society", "Zoë Ünïcode - Hindi", "日本 映画 (2020)",
  "Ελληνικά ΣΟΦΟΣ - HD", "Фильм про любовь 2016", "फिल्म हिन्दी", "Straße of Ï", "İstanbul", "ǅemal", "Zee5 : The Glass Orchard", "Star Plus : Rani Mahal S03",
  "Maple Street 4K", "Show 1999", "Show (2001)", "Show [2002]", "Show - 2003", "Show Name - 2010 - Hindi", "2016", "(2016)", "Title: Subtitle : HD",
  "Name_-2016", "Rocky II", "Rocky 2", "Rocky Part 2", "Ben 10: Alien Force", "VS", "Half", "Will", "Golden", "X", "ab", "Ä", "a-b", "a—b", "a  b",
  "line\nbreak : x", "tab\there", " sep", "a b : c", " lead and trail ", "Zee5 :", "Season ſtory", "Kelvin Show", "SKate", "  ", "", ":", "-",
  "Season 2 : Season 3", "Title Season 2: Season 3 to 5", "Show - Season 1 -", "Pokémon: Détective", "Don ’t", "𝔖how 2020", "Ｆａｔｅ 2019", "ﬁnal Season 2",
  "Very Long " + "Name ".repeat(300) + "2016", "x".repeat(3000), "Season ".repeat(50) + "9",
];

function randomName(): string {
  const base = randomTitle();
  const r = rand();
  const named = r < 0.1 ? base.toUpperCase() : r < 0.2 ? base.toLowerCase() : base;
  return pick(CHANNEL) + named + pick(SUFFIX);
}

const YEARS = [undefined, "", "2016", "2021", "1999", "2019"];
const CATS = [null, "12", "7", ""];
const TMDBS = [null, null, undefined, 0, 100, 101, 102, 9999];

type GroupCase = [string, string, string | null, number | null, string | null];
function groupCases(count: number): GroupCase[] {
  const out: GroupCase[] = [];
  for (const name of HAND) out.push([pick(["movie", "series"]), name, pick(YEARS) ?? null, pick(TMDBS) ?? null, pick(CATS)]);
  for (const name of HAND.slice(0, 60)) out.push(["series", name, null, 100, null], ["series", name, "", null, "12"], ["movie", name, "2016", 101, "7"]);
  while (out.length < count) out.push([pick(["movie", "series", "series"]), randomName(), pick(YEARS) ?? null, pick(TMDBS) ?? null, pick(CATS)]);
  return out;
}

// ── TMDB stand-in ───────────────────────────────────────────────────────────────────────────
const details = new Map<number, any>();
const persons = new Map<number, any>();
let answerFor: (p: string) => any = () => ({ results: [] });
let log: string[] = [];

function installStandIn(axios: any) {
  axios.get = async (url: string) => {
    const p = url.replace("https://api.themoviedb.org/3", "");
    log.push(p);
    if (p.startsWith("/search/")) return { data: answerFor(p) };
    let m = /^\/(?:movie|tv)\/(\d+)\?append_to_response/.exec(p);
    if (m) {
      const id = Number(m[1]);
      return { data: details.has(id) ? details.get(id) : { id, title: "Stand-in", name: "Stand-in" } };
    }
    m = /^\/person\/(\d+)/.exec(p);
    if (m && persons.has(Number(m[1]))) return { data: persons.get(Number(m[1])) };
    m = /^\/tv\/(\d+)\?language/.exec(p);
    if (m && persons.has(Number(m[1]))) return { data: persons.get(Number(m[1])) };
    throw new Error(`no stand-in for ${p}`);
  };
}

const accent = (s: string) => s.replace(/e/g, "é").replace(/a/g, "ä");
let nextResultId = 1000;
function results(q: string, movie: boolean, year: string | undefined, odd: boolean): any[] {
  const out: any[] = [];
  const n = int(7);
  for (let i = 0; i < n; i++) {
    const r = rand();
    const title = r < 0.3 ? q : r < 0.45 ? `${q} Returns` : r < 0.55 ? q.split(" ")[0] : r < 0.65 ? `The ${q}` : r < 0.75 ? randomTitle() : r < 0.8 ? q.toUpperCase() : r < 0.85 ? accent(q) : r < 0.9 ? q.slice(0, -1) : `${randomTitle()} ${q}`;
    const y = year ? Number(year) + pick([-5, -1, 0, 0, 1, 2, 40]) : pick([1980, 1999, 2010, 2016, 2021, 2024]);
    const date = pick([`${y}-05-12`, `${y}-0${1 + int(9)}-1${int(9)}`, `${y}`, "", null, undefined, `${y}-12-01`, "garbage"]);
    const popularity = pick([0, 3.2, 14.9, 77.5, 120, 0.1, null, undefined, "5", 1e300, 55]);
    const o: any = { id: nextResultId++, popularity };
    if (movie || chance(0.2)) { o.title = title; o.original_title = chance(0.7) ? title : randomTitle(); o.release_date = date; }
    if (!movie || chance(0.2)) { o.name = title; o.original_name = chance(0.7) ? title : randomTitle(); o.first_air_date = date; }
    out.push(o);
  }
  if (odd) {
    const k = int(5);
    if (k === 0) out.splice(int(out.length + 1), 0, null);
    else if (k === 1 && out.length) out[int(out.length)].title = 1917;
    else if (k === 2 && out.length) out[int(out.length)].name = { a: 1 };
    else if (k === 3 && out.length) out[int(out.length)].release_date = 2016;
    else if (out.length) out[int(out.length)].popularity = [3];
  }
  return JSON.parse(JSON.stringify(out));
}

// ── invented TMDB details ───────────────────────────────────────────────────────────────────
const PEOPLE = ["Ana Rivera", "Ben Okafor", "Chloe Park", "Dev Malhotra", "Eli Sorensen", "Fatima Zahra", "Gus Hartley", "Hana Ito", "Ivo Petrov", "Jun Wei", "Kofi Mensah", "Lena Vogel", "Mara Quinn", "Noor Haddad", "Omar Reyes", "Pia Larsen", "Quinn Abbott", "Rosa Delgado", "Sami Aziz", "Tara Nguyen", "Uma Pillai", "Vik Bose"];
const CHARS = ["Captain", "The Baker", "Mira", "Old Tom", "", null, "Nurse Kay", "Voice"];
const CODES = ["IN", "GB", "US", "SU", "XC", "XI", "ZZ", "XK", "in", "Gb", "CA", "AU", "FR", "JP", "KR", "NG", "AM", "GE", "IO", "LV"];

function person(i: number, extra: any = {}) {
  return { id: 7000 + i, name: PEOPLE[i % PEOPLE.length], gender: pick([0, 1, 2, 3, 2, 1, null, 5]), profile_path: chance(0.8) ? `/face${i}.jpg` : null, ...extra };
}

function movieDetail(i: number): any {
  const crew: any[] = [
    person(30, { job: "Director", department: "Directing" }), person(31, { job: "Screenplay" }), person(32, { job: "Producer" }), person(31, { job: "Writer" }), person(30, { job: "Director" }),
    person(33, { job: "Novel" }), person(34, { job: "Story" }), person(33, { job: "Novel" }),
  ];
  return {
    id: 5000 + i, imdb_id: `tt${9000000 + i}`, title: randomTitle(), original_title: randomTitle(), overview: "An invented overview.", poster_path: `/poster${i}.jpg`, backdrop_path: `/primary${i}.jpg`,
    release_date: `${1990 + (i % 35)}-0${1 + (i % 9)}-1${i % 9}`, vote_average: 5 + (i % 50) / 10 + 0.04, vote_count: 10 + i * 37, genres: [{ id: 1, name: "Drama" }, { id: 2, name: "Heist" }],
    production_countries: [{ iso_3166_1: "IN", name: "India" }, { iso_3166_1: "GB", name: "United Kingdom" }], original_language: pick(["hi", "en", "ta", "ja"]),
    runtime: 80 + (i % 60), tagline: "  An invented line  ", belongs_to_collection: chance(0.5) ? { id: 9, name: "The Glass Collection" } : null,
    production_companies: Array.from({ length: 6 }, (_, k) => ({ id: k, name: `Studio ${k}` })),
    credits: { cast: Array.from({ length: i % 4 === 0 ? 24 : 5 }, (_, k) => person(k, { character: pick(CHARS), order: chance(0.8) ? k : undefined })), crew },
    videos: { results: [{ site: "Vimeo", type: "Trailer", key: "v1" }, { site: "YouTube", type: "Teaser", key: "t1" }, { site: "YouTube", type: "Trailer", key: "y1" }, { site: "YouTube", type: "Trailer", key: "y2", official: true }] },
    keywords: { id: 1, keywords: [{ id: 10051, name: "heist" }, { id: 9748, name: "revenge" }, { id: 4565, name: "time travel" }, { id: 10051, name: "dup" }, { id: 42, name: "other" }] },
    images: {
      backdrops: [{ file_path: "/b1.jpg", width: 1280, height: 720, vote_average: 5 }, { file_path: "/b2.jpg", width: 3840, height: 2160, vote_average: 4 }, { file_path: "/b3.jpg", width: 3840, height: 2160, vote_average: 6 }, { file_path: "/b4.jpg", width: 1920, height: 1080 }],
      logos: [{ file_path: "/l1.svg", iso_639_1: "en", vote_average: 3 }, { file_path: "/l2.png", iso_639_1: "hi", vote_average: 9 }, { file_path: "/l3.png", iso_639_1: "en", vote_average: 2 }, { file_path: "/l4.png", iso_639_1: "en", vote_average: 5 }],
    },
    external_ids: { imdb_id: `tt${9100000 + i}` },
    release_dates: { results: [{ iso_3166_1: "DE", release_dates: [{ certification: "12" }] }, { iso_3166_1: "IN", release_dates: [{ certification: "" }, { certification: " U/A 13+ " }] }, { iso_3166_1: "US", release_dates: [{ certification: "" }, { certification: "PG-13" }] }] },
  };
}

function tvDetail(i: number): any {
  return {
    id: 6000 + i, name: randomTitle(), original_name: randomTitle(), overview: "An invented series.", poster_path: `/tvposter${i}.jpg`, backdrop_path: `/tvprimary${i}.jpg`,
    first_air_date: `${1995 + (i % 30)}-0${1 + (i % 9)}-0${1 + (i % 9)}`, vote_average: 6 + (i % 40) / 10, vote_count: 5 + i * 11, genres: [{ id: 18, name: "Drama" }, { id: 9648, name: "Mystery" }],
    origin_country: [pick(CODES), pick(CODES)], original_language: "en", episode_run_time: i % 3 === 0 ? [] : [45, 50], last_episode_to_air: { runtime: 42 }, tagline: "",
    networks: [{ id: 1, name: "Channel One" }, { id: 2, name: "Channel Two" }], created_by: [person(40), person(41, { gender: 1 })],
    aggregate_credits: { cast: Array.from({ length: i % 4 === 1 ? 22 : 5 }, (_, k) => person(k, { roles: [{ character: pick(CHARS) }, { character: "Other" }], order: k })) },
    credits: { cast: Array.from({ length: 3 }, (_, k) => person(k, { character: "Credits " + k })), crew: [person(50, { job: "Director" }), person(51, { job: "Teleplay" })] },
    videos: { results: [{ site: "YouTube", type: "Trailer", key: "tvy1" }] },
    keywords: { results: [{ id: 9717, name: "underdog" }, { id: 158718, name: "feel good" }, { id: 9840, name: "feel good 2" }] },
    images: { backdrops: [{ file_path: "/tvb1.jpg", width: 1000, height: 562 }], logos: [{ file_path: "/tvl1.png", iso_639_1: "en", vote_average: 1 }] },
    external_ids: { imdb_id: `tt${9200000 + i}` },
    content_ratings: { results: [{ iso_3166_1: "GB", rating: "15" }, { iso_3166_1: "US", rating: "" }, { iso_3166_1: "US", rating: " TV-14 " }] },
  };
}

type Mutation = (d: any, movie: boolean) => void;
const MUTATIONS: Mutation[] = [
  (d) => { delete d[pick(["overview", "poster_path", "backdrop_path", "tagline", "runtime", "genres", "credits", "videos", "keywords", "images", "external_ids", "original_language", "release_dates", "content_ratings", "created_by", "networks", "production_countries", "origin_country", "belongs_to_collection", "aggregate_credits"])]; },
  (d) => { d[pick(["overview", "poster_path", "tagline", "original_language", "images", "credits", "imdb_id", "genres"])] = null; },
  (d) => { d[pick(["overview", "poster_path", "tagline", "original_language", "backdrop_path"])] = ""; },
  (d) => { d.tagline = pick(["   ", " x ", " a ", "tab\t"]); },
  (d) => { d.vote_average = pick([0, null, 0.04, 9.95, 7.55, 5.05, 1e-3]); },
  (d) => { d.vote_count = pick([0, null, 1, 100000]); },
  (d) => { d.vote_average = "7.5"; },
  (d) => { d.vote_count = "12"; },
  (d) => { d.images = { backdrops: [] }; },
  (d) => { d.images = { backdrops: [{ file_path: "/only.jpg", width: 2000 }] }; },
  (d) => { d.images = { backdrops: [{ file_path: "/a.jpg" }, { file_path: "/b.jpg" }] }; },
  (d) => { d.images = { backdrops: [null, { file_path: "/b.jpg", width: 3 }] }; },
  (d) => { d.images = { backdrops: [{ file_path: "/a.jpg", width: "1920" }, { file_path: "/b.jpg", width: 100 }] }; },
  (d) => { d.images = { backdrops: [{ width: 5000 }, { file_path: "/b.jpg", width: 100 }] }; },
  (d) => { d.images = { logos: [{ file_path: "/l.png" }] }; },
  (d) => { d.images = { logos: [{ file_path: "/a.png", iso_639_1: "en" }, { iso_639_1: "en" }] }; },
  (d) => { d.images = { logos: [{ file_path: "/a.jpg", iso_639_1: null }, { file_path: "/b.png", iso_639_1: "fr", vote_average: 4 }, { file_path: "/c.png", iso_639_1: "fr", vote_average: 4 }] }; },
  (d) => { d.images = { logos: [] }; },
  (d) => { d.images = { logos: [null] }; },
  (d) => { d.credits = { cast: Array.from({ length: 25 }, (_, k) => ({ name: k % 4 === 0 ? "" : PEOPLE[k % PEOPLE.length], id: k, character: k % 3 === 0 ? "" : "Role", order: k % 5 === 0 ? null : k })), crew: [] }; },
  (d) => { d.credits = { cast: [{ name: 5, id: 1 }] }; },
  (d) => { d.credits = { cast: [null] }; },
  (d) => { d.credits = { cast: [{ name: "Solo", id: "x", gender: "2" }], crew: [{ job: "Director", name: "Dir", gender: null }, { job: "Director", name: "Dir" }] }; },
  (d) => { d.credits = { crew: [{ job: "Writer", name: "W", id: 1 }, { job: "Writer", name: "W", id: 2 }, { job: "Teleplay", name: "W" }, { job: "Editor", name: "E" }, { job: 5, name: "N" }] }; },
  (d) => { d.credits = { cast: "oops" }; },
  (d) => { d.credits = 5; },
  (d) => { d.created_by = [{ name: "" }, null, { name: "Maker", id: 5, gender: 3 }]; },
  (d) => { d.created_by = [{ name: 7 }]; },
  (d) => { d.keywords = { keywords: [{ id: "10051" }, { id: 10051 }], results: [{ id: 9748 }] }; },
  (d) => { d.keywords = { results: [null] }; },
  (d) => { d.origin_country = ["IND", "in", "", null, "ZZ", "xk"]; },
  (d) => { d.origin_country = ["US", 5]; },
  (d) => { d.production_countries = [{ name: "" }, { name: "Nowhere" }]; },
  (d) => { d.release_date = d.first_air_date = pick(["2016", "", "2016-5-2", "20161", "1999-12-31", "x"]); },
  (d) => { d.release_date = d.first_air_date = 2016; },
  (d) => { d.runtime = pick([0, "120", -5, null, 90.5, "x", true]); },
  (d) => { d.episode_run_time = pick([[], [0], [null], ["30"], [25.5]]); d.last_episode_to_air = pick([null, { runtime: 20 }, { runtime: "0" }, {}]); },
  (d) => { d.release_dates = { results: [{ iso_3166_1: "GB", release_dates: [{ certification: "15" }] }, { iso_3166_1: "US", release_dates: [] }] }; },
  (d) => { d.release_dates = { results: [null] }; },
  (d) => { d.content_ratings = { results: [{ iso_3166_1: "IN", rating: "A" }, { iso_3166_1: "US", rating: 14 }] }; },
  (d) => { d.videos = { results: [{ site: "YouTube", type: "Trailer", official: true, key: "" }, { site: "YouTube", type: "Trailer", key: "second" }] }; },
  (d) => { d.videos = { results: [null] }; },
  (d) => { d.videos = { results: [{ site: "YouTube", type: "Trailer", key: 5 }] }; },
  (d) => { d.imdb_id = pick(["tt123", "ttx", "tt", 5, "TT123", " tt123"]); d.external_ids = pick([null, { imdb_id: "tt777" }, { imdb_id: 5 }, "x"]); },
  (d) => { d.id = pick(["5", 0, null, 12.5]); },
  (d) => { d.genres = [{ name: "" }, { name: "Odd" }, { id: 3 }]; },
  (d) => { d.genres = [null]; },
  (d) => { d.production_companies = d.networks = [{ name: "A" }, null, { name: "" }, { name: "B" }, { name: "C" }, { name: "D" }, { name: "E" }]; },
  (d) => { d.belongs_to_collection = { name: "" }; },
  (d) => { d.original_title = d.original_name = pick(["", null, 5]); },
  (d) => { d.premiered = "2020-01-01"; d.release_date = d.first_air_date = pick(["2020-01-01", "2020-01-01\n", "2020-1-01", " 2020-01-01"]); },
  (d) => { d.poster_path = d.backdrop_path = pick(["/é.jpg", 5, "x y"]); },
  (d) => { d.aggregate_credits = { cast: [{ name: "Agg", roles: [{ character: "R" }], id: 1 }, { name: "NoRole", roles: [] }, { name: "Null", roles: [null] }, { name: "Str", roles: "x" }] }; },
  (d) => { d.credits = { cast: [{ name: "A", character: null, roles: [{ character: "Z" }] }, { name: "B", character: "", roles: [{ character: "Z" }] }, { name: "C", order: 2.5 }] }; },
];

function variant(base: any, movie: boolean): any {
  const d = clone(base);
  const k = int(4) - 1;
  for (let i = 0; i < k; i++) pick(MUTATIONS)(d, movie);
  return JSON.parse(JSON.stringify(d));
}

// ── IMDb: an index of invented titles ───────────────────────────────────────────────────────
interface Title { id: number; kind: 1 | 2; year: number; endYear: number; votes: number; rating: number; name: string; original?: string; akas?: string[]; directors?: string[]; cast?: string[] }
const TITLES: Title[] = [
  { id: 1100001, kind: 1, year: 2019, endYear: 0, votes: 120000, rating: 78, name: "The Glass Orchard", directors: ["Ana Rivera"], cast: ["Ben Okafor", "Chloe Park", "Dev Malhotra"] },
  { id: 1100002, kind: 1, year: 1984, endYear: 0, votes: 40000, rating: 66, name: "Lunar Harbor", directors: ["Eli Sorensen"], cast: ["Fatima Zahra"] },
  { id: 1100003, kind: 1, year: 2021, endYear: 0, votes: 90000, rating: 71, name: "Lunar Harbor", directors: ["Gus Hartley"], cast: ["Hana Ito", "Ivo Petrov"] },
  { id: 1100004, kind: 2, year: 2008, endYear: 2013, votes: 250000, rating: 88, name: "Maple Street", akas: ["Maple Strasse", "Rue Érable"], directors: ["Jun Wei"], cast: ["Kofi Mensah"] },
  { id: 1100005, kind: 2, year: 2018, endYear: 0, votes: 3000, rating: 61, name: "Maple Street", directors: ["Lena Vogel"], cast: ["Mara Quinn"] },
  { id: 1100006, kind: 1, year: 2016, endYear: 0, votes: 500, rating: 55, name: "Silver Fox & Co", original: "Silver Fox and Company", cast: ["Noor Haddad"] },
  { id: 1100007, kind: 1, year: 2024, endYear: 0, votes: 0, rating: 0, name: "Echo Gate", directors: ["Omar Reyes"] },
  { id: 1100008, kind: 1, year: 2010, endYear: 0, votes: 70000, rating: 80, name: "Don't Look Up Tonight", akas: ["Ne Regarde Pas"], directors: ["Pia Larsen"], cast: ["Quinn Abbott"] },
  { id: 1100009, kind: 1, year: 1999, endYear: 0, votes: 15000, rating: 72, name: "Café Society Blues", original: "Café Société", directors: ["Rosa Delgado"], cast: ["Sami Aziz"] },
  { id: 1100010, kind: 2, year: 2015, endYear: 2018, votes: 18000, rating: 75, name: "Willow Summit", directors: ["Tara Nguyen"], cast: ["Uma Pillai", "Vik Bose"] },
  { id: 1100011, kind: 2, year: 2022, endYear: 0, votes: 9000, rating: 69, name: "The Ember Line", akas: ["Ember Line"], directors: ["Ana Rivera"], cast: ["Ben Okafor"] },
  { id: 1100012, kind: 1, year: 2000, endYear: 0, votes: 22000, rating: 64, name: "The Queen", directors: ["Dev Malhotra"] },
  { id: 1100013, kind: 1, year: 2006, endYear: 0, votes: 22000, rating: 64, name: "The Queen", directors: ["Eli Sorensen"] },
  { id: 1100014, kind: 1, year: 2017, endYear: 0, votes: 12, rating: 40, name: "Copper Road 2", directors: ["Fatima Zahra"] },
  { id: 1100015, kind: 1, year: 2020, endYear: 0, votes: 800, rating: 58, name: "Tide", directors: ["Gus Hartley"] },
  { id: 1100016, kind: 1, year: 2012, endYear: 0, votes: 3, rating: 30, name: "Stone Wind Song", cast: ["Hana Ito"] },
  { id: 1100017, kind: 2, year: 2001, endYear: 2004, votes: 60000, rating: 84, name: "Night Code", akas: ["Nachtcode"], directors: ["Ivo Petrov"] },
  { id: 1100018, kind: 1, year: 1950, endYear: 0, votes: 7000, rating: 77, name: "Garden Run: Part One", directors: ["Jun Wei"] },
  { id: 1100019, kind: 1, year: 2003, endYear: 0, votes: 5000, rating: 59, name: "Fox", directors: ["Kofi Mensah"] },
  { id: 1100020, kind: 1, year: 2013, endYear: 0, votes: 30000, rating: 70, name: "Ünïcode Straße", directors: ["Lena Vogel"], cast: ["Mara Quinn"] },
];

async function buildImdbIndex(dataDir: string, keyOf: (s: string) => string, hashOf: (s: string) => number) {
  const sqlite3 = (await import("sqlite3")).default;
  const file = path.join(dataDir, "imdb.db");
  const db = new sqlite3.Database(file);
  const run = (sql: string, p: unknown[] = []) => new Promise<void>((res, rej) => db.run(sql, p, (e: any) => (e ? rej(e) : res())));
  const exec = (sql: string) => new Promise<void>((res, rej) => db.exec(sql, (e: any) => (e ? rej(e) : res())));
  await exec("CREATE TABLE titles (id INTEGER PRIMARY KEY, kind INTEGER NOT NULL, year INTEGER NOT NULL, endYear INTEGER NOT NULL, votes INTEGER NOT NULL, rating INTEGER NOT NULL);"
    + "CREATE TABLE names_raw (key TEXT NOT NULL, id INTEGER NOT NULL, own INTEGER NOT NULL);"
    + "CREATE TABLE meta (k TEXT PRIMARY KEY, v TEXT);");
  for (const t of TITLES) {
    await run("INSERT INTO titles VALUES (?,?,?,?,?,?)", [t.id, t.kind, t.year, t.endYear, t.votes, t.rating]);
    for (const k of new Set([keyOf(t.name), keyOf(t.original ?? t.name)])) {
      if (!k) continue;
      await run("INSERT INTO names_raw VALUES (?,?,1)", [k, t.id]);
      if (k.startsWith("the ")) await run("INSERT INTO names_raw VALUES (?,?,1)", [k.slice(4), t.id]);
    }
    for (const aka of t.akas ?? []) {
      const k = keyOf(aka);
      if (!k) continue;
      await run("INSERT INTO names_raw VALUES (?,?,0)", [k, t.id]);
      if (k.startsWith("the ")) await run("INSERT INTO names_raw VALUES (?,?,0)", [k.slice(4), t.id]);
    }
  }
  await exec("CREATE TABLE names (key TEXT NOT NULL, id INTEGER NOT NULL, own INTEGER NOT NULL);"
    + "INSERT INTO names SELECT key, id, MAX(own) FROM names_raw GROUP BY key, id; DROP TABLE names_raw; CREATE INDEX names_key ON names (key);"
    + "CREATE TABLE credits (id INTEGER PRIMARY KEY, d BLOB NOT NULL);");
  for (const t of TITLES) {
    const dirs = (t.directors ?? []).map(hashOf), cast = (t.cast ?? []).map(hashOf);
    if (!dirs.length && !cast.length) continue;
    await run("INSERT INTO credits VALUES (?,?)", [t.id, Buffer.from(Int32Array.from([dirs.length, ...dirs, ...cast]).buffer)]);
  }
  await run("INSERT INTO meta VALUES ('builtAt', ?), ('titles', ?), ('names', ?)", ["1766400000000", String(TITLES.length), "0"]);
  const all = (sql: string) => new Promise<any[]>((res, rej) => db.all(sql, (e: any, r: any[]) => (e ? rej(e) : res(r))));
  const dump = {
    titles: (await all("SELECT id, kind, year, endYear, votes, rating FROM titles ORDER BY id")).map((r) => [r.id, r.kind, r.year, r.endYear, r.votes, r.rating]),
    names: (await all("SELECT key, id, own FROM names ORDER BY rowid")).map((r) => [r.key, r.id, r.own]),
    credits: (await all("SELECT id, hex(d) AS h FROM credits ORDER BY id")).map((r) => [r.id, String(r.h).toLowerCase()]),
    meta: (await all("SELECT k, v FROM meta ORDER BY k")).map((r) => [r.k, r.v]),
  };
  await new Promise<void>((res) => db.close(() => res()));
  return dump;
}

const bits = (x: number) => { const b = Buffer.alloc(8); b.writeDoubleBE(x); return b.toString("hex"); };

async function main() {
  const { initDB } = await import("../../../src/db");
  await initDB();
  const { loadSettings, saveSetting } = await import("../../../src/config/settings");
  await loadSettings();
  await saveSetting("tmdbToken", "invented-token-for-the-recording");
  const me = await import("../../../src/content/metaEnrichment");
  const tm = await import("../../../src/content/titleMerges");
  const tmdb = await import("../../../src/content/tmdb");
  const imdb = await import("../../../src/content/imdbIndex");
  const { dataDir } = await import("../../../src/infra/paths");
  const { countryLabel } = await import("../../../src/content/countryNames");
  // The module Node loads for src/ may be the CommonJS or the ES build of axios: both get the stand-in.
  installStandIn((await import("axios")).default);
  installStandIn(createRequire(import.meta.url)("axios"));
  const caught = async <T>(f: () => Promise<T> | T): Promise<{ out?: T; threw: boolean }> => { try { return { out: await f(), threw: false }; } catch { return { threw: true }; } };

  // ── group keys ──
  const cases = groupCases(420);
  const rec = (c: GroupCase) => [...c, me.naturalGroupKeyFor(c[0] as any, c[1], c[2], c[3], c[4]), me.groupKeyFor(c[0] as any, c[1], c[2], c[3], c[4]), me.displayNameOf(c[0], c[1])];
  const plain = cases.map(rec);
  const tmdbCases = plain.filter((c) => c[3]);
  const seriesCase = plain.find((c) => c[0] === "series" && c[3]);
  const movieKeys = [...new Set(tmdbCases.filter((c) => c[0] === "movie").map((c) => c[5] as string))].slice(0, 6);
  const mergeList = [
    { type: "movie" as const, from: movieKeys[0], to: movieKeys[1] },
    { type: "movie" as const, from: movieKeys[1], to: movieKeys[2] },
    { type: "movie" as const, from: movieKeys[3], to: movieKeys[4] },
    { type: "movie" as const, from: movieKeys[4], to: movieKeys[3] },
    ...(seriesCase ? [{ type: "series" as const, from: seriesCase[5] as string, to: "series:somewhere else:tmdb1" }] : []),
  ];
  for (const m of mergeList) await tm.addTitleMerge({ ...m, fromName: "a", toName: "b" });
  const listed = mergeList.map((m) => ({ ...m, fromName: "a", toName: "b", at: "2026-12-22T00:00:00.000Z" }));
  const merged = [...tmdbCases.map((c) => c.slice(0, 5) as GroupCase), ...groupCases(60).slice(-40)].map(rec);
  const groups = [
    { merges: [], resolved: {}, cases: plain },
    { merges: mergeList.map((m) => [m.from, m.to]), resolved: Object.fromEntries(tm.resolveMerges(listed)), cases: merged },
  ];

  // ── folding ──
  const foldTexts = [...HAND, ...plain.slice(0, 120).map((c) => c[5] as string), "!!!", "...", "–––", "a - b", "a—b", "a  b", "'", "’", "‘x’", "´`", " ", "", "a-!-b", "x−y", "a‐b―c", "tab\tx", "  "];
  const folds = foldTexts.map((s) => [s, me.foldKeyPunctuation(s)]);

  // ── searches ──
  const queryNames: [string, string | null][] = [];
  for (const name of HAND) queryNames.push([name, pick(YEARS) ?? null], [name, "2016"]);
  while (queryNames.length < 380) queryNames.push([randomName(), pick(YEARS) ?? null]);
  const queries = queryNames.map(([name, year]) => [name, year, tmdb.tmdbQueries(name, year ?? undefined), tmdb.titleYearOf(name)]);

  // ── choosing ──
  const picks: any[] = [];
  for (let i = 0; i < 150; i++) {
    const [name, year] = pick(queryNames);
    const qs = tmdb.tmdbQueries(name, year ?? undefined);
    if (!qs.length) continue;
    const q = pick(qs);
    const movie = chance(0.5);
    const list = results(q.query, movie, q.year, chance(0.12));
    const titleYear = chance(0.5) ? tmdb.titleYearOf(name) : pick([null, 2016, 2019, 1999]);
    const fullTitle = chance(0.5) ? q.query : pick([null, "", name, `${q.query} 2016`]);
    const got = await caught(() => tmdb.pickResult(list, q, movie ? "movie" : "tv", titleYear, fullTitle));
    picks.push({ results: list, query: { query: q.query, year: q.year ?? null, strict: q.strict }, movie, titleYear, fullTitle, picked: got.threw ? null : got.out ? list.indexOf(got.out) : null, threw: got.threw });
  }
  const oneWords = ["vs", "half", "will", "golden", "bohurupi", "a b", ""].flatMap((w) => [["bahurupi"], ["w x"], ["half"], ["harry potter"], ["bohurupi", "x"]].map((names) => [w, names, tmdb.oneWordFits(w, names)]));
  void oneWords;

  const fetches: any[] = [];
  for (let i = 0; i < 90; i++) {
    const [name, year] = i < HAND.length / 2 ? [HAND[i * 2], pick(YEARS) ?? null] : pick(queryNames);
    const movie = chance(0.5);
    const odd = chance(0.08);
    const answers = new Map<string, any>();
    answerFor = (p) => {
      if (!answers.has(p)) {
        const m = /query=([^&]*)/.exec(p)!;
        const y = /(?:year|first_air_date_year)=(\d+)/.exec(p)?.[1];
        answers.set(p, chance(0.05) ? pick([null, { results: null }, { results: "x" }, {}]) : { results: results(decodeURIComponent(m[1]), movie, y, odd) });
      }
      return answers.get(p);
    };
    log = [];
    const got = await caught(() => (movie ? tmdb.fetchMovieMeta(name, year ?? undefined) : tmdb.fetchTVMeta(name, year ?? undefined)));
    const asked = log.filter((p) => p.startsWith("/search/"));
    const detail = log.find((p) => /^\/(movie|tv)\/\d+\?/.test(p));
    fetches.push({ movie, name, year, answers: Object.fromEntries(asked.map((p) => [p, answers.get(p)?.results ?? null])), asked, id: got.threw || !detail ? null : Number(/\/(\d+)\?/.exec(detail)![1]), threw: got.threw });
  }
  answerFor = () => ({ results: [] });

  // ── small helpers ──
  const years = ["Show 2016", "Released 1999-05-01", "x2016", "2016x", "no year", "added 2024-01-01 and 1950", "20161", "", "1899", "2100", "19999", "(2001)", "٢٠١٦ 2017"].map((s) => [s, (String(s || "").match(/\b(19|20)\d{2}\b/) ?? [""])[0]]);
  const lists = ["a, b ,c", " , ,", "", "one", "x,,y", "é, ü", ",lead"].map((s) => [s, s.split(",").map((x) => x.trim()).filter(Boolean)]);
  const plots = [{ plot: "A story." }, { plot: " - " }, { plot: "-" }, { description: "No Description Available" }, { plot: "", description: "Fallback" }, { plot: null, description: " Desc " }, {}, { plot: "  " }, { description: "NO DESCRIPTION AVAILABLE " }].map((i: any) => {
    const p = String(i?.plot ?? i?.description ?? "").trim();
    return [i, p && p !== "-" && p.toLowerCase() !== "no description available" ? p : null];
  });
  const numbers = ["", " 12 ", "1e3", "0x1f", "0b101", "0o17", "-5", "+5", "5.", ".5", "abc", "1_0", "Infinity", "-Infinity", "12px", "0.1", "007", "1e", "  \n", "2016", "1E-2", "0x", "- 5"].map((s) => { const n = Number(s); return [s, Number.isNaN(n) ? null : Number.isFinite(n) ? n : String(n)]; });
  const uris = ["a b", "é", "Don't (Look) Up!", "a&b=c", "日本", "~*-_.", "100%", "x/y?z", "𝔖"].map((s) => [s, encodeURIComponent(s)]);

  // ── TMDB answers ──
  const metaSources: { movie: boolean; detail: any }[] = [];
  for (let i = 0; i < 56; i++) metaSources.push({ movie: i % 2 === 0, detail: i < 24 ? (i % 2 === 0 ? movieDetail(i) : tvDetail(i)) : variant(i % 2 === 0 ? movieDetail(i) : tvDetail(i), i % 2 === 0) });
  const metas: any[] = [];
  for (const [k, { movie, detail }] of metaSources.entries()) {
    details.set(100000 + k, detail);
    const got = await caught(() => tmdb.fetchMetaByTmdbId(movie ? "movie" : "tv", 100000 + k));
    metas.push({ movie, detail, meta: got.threw || !got.out ? null : JSON.parse(JSON.stringify(got.out)), threw: got.threw });
  }
  const codes = [];
  for (let a = 65; a <= 90; a++) for (let b = 65; b <= 90; b++) codes.push(String.fromCharCode(a, b));
  const countries = [...codes, "in", "Gb", "xk", "IND", "419", "", "ſu", "K", "U1"].map((c) => [c, countryLabel(c)]);
  const genders: any[] = [];
  for (const v of [0, 1, 2, 3, 4, -1, "2", "x", "", null, true, false, 2.5, "3", " 1 ", "0x1", 1e3, -0]) genders.push({ has: true, v, out: tmdb.genderOf(v) });
  genders.push({ has: false, out: tmdb.genderOf(undefined) });
  for (const v of [[], {}, [2]]) genders.push({ has: true, v, out: tmdb.genderOf(v), odd: true });
  const personAnswers: any[] = [
    null, {}, { id: 0 }, { id: 5 }, { id: 5, name: "Ana Rivera", biography: "  Bio  ", known_for_department: "Acting", birthday: "1980-01-01", deathday: null, place_of_birth: "Town", profile_path: "/x.jpg", gender: 1 },
    { id: 6, name: "", biography: "   ", gender: null }, { id: 7, gender: "2", profile_path: "" }, { id: 8, name: 5 }, "text", 7, { id: "x", name: "S" }, { id: 9, gender: 9 },
  ];
  const personsOut: any[] = [];
  for (let i = 0; i < personAnswers.length; i++) {
    persons.set(800 + i, personAnswers[i]);
    const got = await caught(() => tmdb.fetchPerson(800 + i));
    personsOut.push([personAnswers[i], got.threw ? null : got.out ?? null]);
  }
  const seasonAnswers: any[] = [null, {}, { number_of_seasons: 3 }, { number_of_seasons: 0 }, { number_of_seasons: "4" }, { number_of_seasons: 2.5 }, { number_of_seasons: null }, { number_of_seasons: -1 }, { number_of_seasons: true }];
  const seasons: any[] = [];
  for (let i = 0; i < seasonAnswers.length; i++) {
    persons.set(900 + i, seasonAnswers[i]);
    const got = await caught(() => tmdb.fetchTvSeasonCount(900 + i));
    seasons.push([seasonAnswers[i], got.threw ? null : got.out ?? null]);
  }

  // What is stored of a TMDB answer (enrichLocalTitle: no portal fallbacks), or of none.
  const { ContentMeta } = await import("../../../src/models/ContentMeta");
  const { ContentGenre } = await import("../../../src/models/ContentGenre");
  const { ContentCountry } = await import("../../../src/models/ContentCountry");
  const { ContentTheme } = await import("../../../src/models/ContentTheme");
  const resolved: any[] = [];
  for (let i = 0; i < 24; i++) {
    const { movie } = metaSources[i];
    const year = pick(["", "2016", "1999"]);
    const type = movie ? "movie" : "series";
    const contentId = `${type}_${i}`;
    await me.enrichLocalTitle({ contentId, type, name: `Invented ${i}`, year, tmdbId: 100000 + i });
    const row: any = await ContentMeta.findByPk(contentId, { raw: true });
    const tags = async (M: any) => ((await M.findAll({ where: { contentId }, raw: true })) as any[]).map((r) => r.value);
    resolved.push({
      meta: i, year,
      resolved: { year: row.year, poster: row.poster, overview: row.overview, source: row.source, tmdbId: row.tmdbId, genres: await tags(ContentGenre), countries: await tags(ContentCountry), themes: await tags(ContentTheme) },
    });
  }
  const unmatched: any[] = [];
  for (let i = 0; i < 4; i++) {
    const year = ["", "2016", "1999", "2020"][i];
    const contentId = `movie_u${i}`;
    details.set(4_000_000 + i, null);
    await me.enrichLocalTitle({ contentId, type: "movie", name: `Nothing ${i}`, year, tmdbId: 4_000_000 + i });
    const row: any = await ContentMeta.findByPk(contentId, { raw: true });
    unmatched.push({ year, resolved: { year: row.year, poster: row.poster, overview: row.overview, source: row.source, genres: [] } });
  }

  // ── IMDb ──
  const keyStrings = [
    ...HAND.slice(0, 90), "Amélie", "Fast & Furious", "Don't Look Up", "Spider-Man: No Way Home", "Ｆａｔｅ", "ﬁnal", "Ⅳ", "½", "İstanbul", "ǅ", "K", "ſ", "’", "x’y", "é", "ℂ", "㎏", "𝟙𝟚", "​", "Ñandú",
    ...Array.from({ length: 1200 }, () => {
      const pool = [..."abcXYZ019 '&-`!.,é É ñ ß ø æ œ Ω ΣσςЖй日本語한국ि्́̈’‘ﬁ½²¹™＆＇Ａｂ１ℂ㎏𝟙𝔖😀 Kſİ "];
      return Array.from({ length: int(10) }, () => pick(pool)).join("");
    }),
  ];
  // The folding as the Rust code does it, checked against Node's own functions here.
  const table: [number, string][] = [];
  for (let cp = 0x80; cp <= 0x10ffff; cp++) {
    if (cp >= 0xd800 && cp <= 0xdfff) continue;
    const f = String.fromCodePoint(cp).toLowerCase().normalize("NFKD").replace(/\p{M}/gu, "").replace(/[^\x00-\x7f’]/gu, "~");
    if (f !== "~") table.push([cp, f]);
  }
  const foldMap = new Map(table);
  const simulate = (s: string, person: boolean) => {
    let t = "";
    for (const c of s) { const cp = c.codePointAt(0)!; t += cp < 0x80 ? c.toLowerCase() : foldMap.get(cp) ?? "~"; }
    if (!person) t = t.replace(/&/g, " and ");
    t = t.replace(person ? /['’`.]/g : /['’`]/g, "");
    return t.replace(/[^a-z0-9]+/g, " ").trim();
  };
  const hashOfText = (s: string) => { let h = 0x811c9dc5; for (let i = 0; i < s.length; i++) { h ^= s.charCodeAt(i); h = Math.imul(h, 0x01000193); } return s ? h | 0 : 0; };
  for (const s of keyStrings) {
    if (simulate(s, false) !== imdb.imdbKey(s)) throw new Error(`the fold table does not give imdbKey of ${JSON.stringify(s)}`);
    if (hashOfText(simulate(s, true)) !== imdb.personHash(s)) throw new Error(`the fold table does not give personHash of ${JSON.stringify(s)}`);
  }
  const keys = keyStrings.map((s) => [s, imdb.imdbKey(s), imdb.personHash(s)]);
  const logs: [number, string][] = [];
  const logAt = new Set<number>();
  for (let v = 0; v <= 400; v++) logAt.add(v + 1);
  for (let e = 1; e <= 7; e++) for (const d of [-1, 0, 1]) logAt.add(10 ** e + d);
  for (let i = 0; i < 400; i++) logAt.add(1 + int(3_000_000));
  for (const x of logAt) logs.push([x, bits(Math.log10(x))]);

  const dump = await buildImdbIndex(dataDir, imdb.imdbKey, imdb.personHash);
  const decorate = (t: Title) => {
    const base = pick([t.name, t.name.toUpperCase(), t.name.toLowerCase(), (t.original ?? t.name), t.akas?.[0] ?? t.name]);
    return pick(CHANNEL) + base + pick(SUFFIX);
  };
  const peopleFor = (t: Title) => {
    const r = rand();
    if (r < 0.4) return null;
    if (r < 0.55) return { directors: (t.directors ?? ["Nobody Known"]).join(", "), cast: (t.cast ?? []).join(", "), imdbRating: String(t.rating / 10) };
    if (r < 0.7) return { directors: "Someone Else", cast: "A. Nobody, Bee Bee, Cee Cee, Dee Dee", imdbRating: t.rating / 10 + 3 };
    if (r < 0.8) return { directors: (t.cast ?? [])[0] ?? "N/A", cast: [(t.cast ?? [])[0] ?? "x", "Zed Zed"], imdbRating: null };
    if (r < 0.9) return { directors: null, cast: "Unknown, none, ---, na, n/a, Ab", imdbRating: "x" };
    return { directors: ["Ana Rivera", 5, null], cast: 12, imdbRating: " 7.5 " };
  };
  const matches: any[] = [];
  for (let i = 0; i < 520; i++) {
    const t = pick(TITLES);
    const name = chance(0.1) ? randomName() : chance(0.08) ? "Lunar Harbor " + pick(SUFFIX) : decorate(t);
    const series = chance(0.8) ? t.kind === 2 : chance(0.5);
    const year = pick([0, t.year, t.year, t.year + 1, t.year - 1, t.year + 5, t.endYear || t.year + 3, 2024]);
    const people = peopleFor(t);
    const got = await caught(() => imdb.matchImdb(name, series ? "series" : "movie", year, people as any));
    matches.push({ name, series, year, people, out: got.threw ? null : got.out ?? null, threw: got.threw });
  }
  const fits: any[] = [];
  for (let i = 0; i < 200; i++) {
    const t = pick(TITLES);
    const other = chance(0.4) ? pick(TITLES) : t;
    const id = chance(0.05) ? pick(["tt9999999", "x", "tt", "tt12a"]) : `tt${String(other.id).padStart(7, "0")}`;
    const name = chance(0.2) ? "Lunar Harbor" : decorate(t);
    fits.push([name, id, await imdb.nameFits(name, id)]);
  }
  const titleYears: any[] = [];
  for (const id of [...TITLES.map((t) => `tt${t.id}`), "tt42", "x", "tt"]) titleYears.push([id, await imdb.imdbTitleYears(id)]);
  const tags = ["", " - Eng Dub HD", " (Telugu)", " 4K", " 2016", " (2016) Hindi", ": Season 2", " S03", " Season 1 to current", " - PT", " Part 2", " 2", " Returns", ": The Clone Wars", " Alien Force", " and the City", " 10",
    " S1E2", " s12e345", " S123", " e12", " E1234", " Series 4", " Season", " Part IV", " vol ii", " 1999 2021 2039 2040", " to current complete", " Season 12 Episode 3", " Chapter xi", " II", "Season ſ", " 4k hdr hindi"].map((s) => [s, imdb.onlyTagsLeft(s)]);
  const hashes = [
    { directors: "Christopher Nolan, Emma Thomas", cast: "Cillian Murphy / Emily Blunt; Matt Damon | Florence Pugh, Rami Malek" }, { directors: null, cast: null }, { directors: ["A B C", "Dd", "N/A"], cast: [" Zed Zed ", "zed zed"] },
    { directors: "a,b,c", cast: "---, unknown, NONE, NA, n/a, x y" }, { directors: 7, cast: true }, { directors: "Amélie Poulain; Amelie Poulain", cast: "O'Brien Pat, O’Brien Pat, Mr. T.Rex" }, { directors: ["X Y", null, false], cast: "" },
  ].map((p) => [p, imdb.portalPeopleHashes(p as any)]);
  const evidence: any[] = [];
  for (let i = 0; i < 60; i++) {
    const h = (n: number) => imdb.personHash(`Person ${n}`);
    const dirs = Array.from({ length: int(4) }, () => h(int(6))), cast = Array.from({ length: int(5) }, () => h(int(10)));
    const credits = chance(0.15) ? (chance(0.5) ? undefined : []) : [...Array.from({ length: int(3) }, () => ({ h: h(int(6)), role: 1 })), ...Array.from({ length: int(5) }, () => ({ h: h(int(10)), role: 2 }))];
    evidence.push({ dirs, cast, credits: credits ?? null, out: imdb.peopleEvidence(dirs, cast, credits) });
  }
  const decides: any[] = [];
  for (let i = 0; i < 120; i++) {
    const y = (): { year: number; endYear: number } | null => (chance(0.1) ? null : { year: pick([0, 1994, 2004, 2008, 2014, 2016, 2019]), endYear: pick([0, 0, 2008, 2011, 2012, 2021]) });
    const type = pick(["movie", "series"] as const), pyear = pick([0, 2010, 2016, 2019, 2026]), nyear = pick([null, 2016, 2014, 2017]), now = y(), pk = y(), votes = pick([5, 20, 400000]);
    decides.push([type, pyear, nyear, now, pk, votes, imdb.yearDecides(type, pyear, nyear, now, pk, votes)]);
  }
  const parseYears = ["2016", "2016-05-01", " 1999", "x", "", "0", "+2020", "-5", "20x", "0x10", "٢٠١٦", "007", "2016.9"].map((s) => [s, parseInt(s, 10) || 0]);

  const imdbPart = { db: dump, keys, logs, tags, hashes, evidence, decides, years: parseYears, matches, fits, titleYears, builtAt: await imdb.imdbBuiltAt() };
  const write = (file: string, data: unknown) => {
    const text = JSON.stringify(data) + "\n";
    if (text.length > 400_000) throw new Error(`${file} is ${text.length} bytes (the limit is 400 KB)`);
    fs.writeFileSync(path.join(here, file), text);
    return text.length;
  };
  const sizes = [
    write("match-rules.json", { groups, folds, queries, years, lists, plots, numbers, uris }),
    write("match-picks.json", { picks, fetches }),
    write("match-imdb.json", { imdb: imdbPart }),
    write("match-meta.json", { metas, countries, genders, persons: personsOut, seasons, resolved, unmatched }),
  ];

  if (process.env.MATCH_RULES_TABLES) {
    const rows: string[] = [];
    for (let i = 0; i < table.length; ) {
      let j = i;
      while (j + 1 < table.length && table[j + 1][0] === table[j][0] + 1 && table[j + 1][1] === table[i][1]) j++;
      const text = JSON.stringify(table[i][1]).replace(/\\u([0-9a-f]{4})/g, "\\u{$1}");
      rows.push(`    (0x${table[i][0].toString(16)}, 0x${table[j][0].toString(16)}, ${text}),`);
      i = j + 1;
    }
    const regions = codes.map((c) => [c, countryLabel(c)]).filter(([c, l]) => l !== c).map(([c, l]) => `    (${JSON.stringify(c)}, ${JSON.stringify(l)}),`);
    fs.writeFileSync(process.env.MATCH_RULES_TABLES, JSON.stringify({ fold: rows.join("\n"), regions: regions.join("\n") }));
  }
  const n = (a: unknown[]) => a.length;
  console.log(`match-rules/picks/imdb/meta.json ${sizes.join("/")} bytes: groups ${groups.map((g) => n(g.cases)).join("+")}, folds ${n(folds)}, queries ${n(queries)}, picks ${n(picks)}, fetches ${n(fetches)}, keys ${n(keys)}, matches ${n(matches)} (${matches.filter((m) => m.out).length} found), fits ${n(fits)}`);
  console.log(`metas ${n(metas)} (${metas.filter((m) => m.threw).length} threw), countries ${n(countries)}, resolved ${n(resolved)}`);
  process.exit(0);
}

main().catch((e) => { console.error(e); process.exit(1); });
