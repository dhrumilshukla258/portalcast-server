// Writes rust/crates/tv/src/sports_fold.in (what this Node's engine does for each character: NFKD without
// marks, lowercase, letters and numbers, cased and case-ignorable, checked against sports.ts `norm`
// itself) and rust/tests/cases/sports.json: the matcher inputs and outputs of content/sports.ts
// (norm, needlesOf, liveName, programmeMatches, guideGamesFrom, sportOf, leagueName,
// cleanLeagueChoice, parseDays) and whole answers of GET /api/v2/sports and /sports/leagues from
// Node's own routes, on a stubbed schedule source, a stored TV guide and a fixed clock. Each
// answer records the message Node would send before it (infra/sportsOnline.ts) and after the
// load it may wait for.
// Run: node scripts/in-temp.mjs rust/tests/cases/gen-sports.ts   (about two minutes: Node waits for real timers)
import fs from "fs";
import os from "os";
import path from "path";
import http from "http";
import https from "https";
import { createRequire } from "module";

// Nothing may leave this process: the schedule source is stubbed below.
for (const m of [http, https] as any[]) m.request = () => { throw new Error("network is off in gen-sports"); };

const SECRET = "test-secret-for-the-route-parity-cases-only-9876543210";
process.env.JWT_SECRET = SECRET;
process.env.SQLITE_DB_PATH = fs.mkdtempSync(path.join(os.tmpdir(), "pc-gen-sports-"));
const here = path.dirname(new URL(import.meta.url).pathname.replace(/^\/([A-Za-z]:)/, "$1"));

let seed = 0x5eed2027;
const rand = () => { seed = (seed + 0x6d2b79f5) | 0; let t = Math.imul(seed ^ (seed >>> 15), 1 | seed); t = (t + Math.imul(t ^ (t >>> 7), 61 | t)) ^ t; return ((t ^ (t >>> 14)) >>> 0) / 4294967296; };
const pick = <T,>(a: readonly T[]): T => a[Math.floor(rand() * a.length)];
const chance = (p: number) => rand() < p;

// ---- 1. The character tables -------------------------------------------------------------------

const rsString = (s: string) => `"${[...s].map((c) => {
  const cp = c.codePointAt(0)!;
  if (c === '"') return '\\"';
  if (c === "\\") return "\\\\";
  return cp >= 0x20 && cp < 0x7f ? c : `\\u{${cp.toString(16)}}`;
}).join("")}"`;

function foldTables() {
  const dropped: [number, number][] = [];
  const decomposed: [number, string][] = [];
  const lowered: [number, string][] = [];
  const word: [number, number][] = [];
  const cased: [number, number][] = [];
  const ignorable: [number, number][] = [];
  const add = (list: [number, number][], cp: number) => {
    const last = list[list.length - 1];
    if (last && last[1] === cp - 1) last[1] = cp;
    else list.push([cp, cp]);
  };
  const isWord = /[\p{L}\p{N}]/u, isCased = /\p{Cased}/u, isIgnorable = /\p{Case_Ignorable}/u;
  for (let cp = 0; cp <= 0x10ffff; cp++) {
    if (cp >= 0xd800 && cp <= 0xdfff) continue;
    const ch = String.fromCodePoint(cp);
    if (isIgnorable.test(ch)) add(ignorable, cp);
    if (cp < 0x80) continue;
    if (isWord.test(ch)) add(word, cp);
    if (isCased.test(ch)) add(cased, cp);
    if (cp !== 0x3a3) { const l = ch.toLowerCase(); if (l !== ch) lowered.push([cp, l]); }
    if (cp >= 0xac00 && cp <= 0xd7a3) continue; // Hangul syllables: by arithmetic
    const d = ch.normalize("NFKD").replace(/\p{M}+/gu, "");
    if (d === ch) continue;
    if (d === "") add(dropped, cp);
    else decomposed.push([cp, d]);
  }
  const ranges = (name: string, list: [number, number][]) => `const ${name}: &[(u32, u32)] = &[\n${list.map(([a, b]) => `    (0x${a.toString(16)}, 0x${b.toString(16)}),`).join("\n")}\n];\n`;
  const pairs = (name: string, list: [number, string][]) => `const ${name}: &[(u32, &str)] = &[\n${list.map(([a, s]) => `    (0x${a.toString(16)}, ${rsString(s)}),`).join("\n")}\n];\n`;
  const text = `// Written by rust/tests/cases/gen-sports.ts: what Node's engine does for each character beyond ASCII.\n` +
    `// DROPPED: NFKD leaves nothing of it once marks are removed. DECOMPOSED: what it becomes. LOWERED: its lowercase\n` +
    `// (the sigma is handled by the code). WORD: a letter or a number. CASED and CASE_IGNORABLE: for the final sigma.\n` +
    ranges("DROPPED", dropped) + pairs("DECOMPOSED", decomposed) + pairs("LOWERED", lowered) + ranges("WORD", word) + ranges("CASED", cased) + ranges("CASE_IGNORABLE", ignorable);
  fs.writeFileSync(path.join(here, "..", "..", "crates", "tv", "src", "sports_fold.in"), text);
  return { dropped, decomposed, lowered, word, cased, ignorable };
}

type Tables = ReturnType<typeof foldTables>;

/** sports.rs norm, in TypeScript on the tables: checked against the real one below. */
function tableNorm(t: Tables, s: string): string {
  const inRanges = (list: [number, number][], cp: number) => {
    let lo = 0, hi = list.length - 1;
    while (lo <= hi) { const mid = (lo + hi) >> 1; if (list[mid][1] < cp) lo = mid + 1; else if (list[mid][0] > cp) hi = mid - 1; else return true; }
    return false;
  };
  const find = (list: [number, string][], cp: number) => {
    let lo = 0, hi = list.length - 1;
    while (lo <= hi) { const mid = (lo + hi) >> 1; if (list[mid][0] < cp) lo = mid + 1; else if (list[mid][0] > cp) hi = mid - 1; else return list[mid][1]; }
    return undefined;
  };
  const chars: number[] = [];
  for (const c of s) {
    const u = c.codePointAt(0)!;
    if (u < 0x80) chars.push(u);
    else if (u >= 0xac00 && u <= 0xd7a3) {
      const x = u - 0xac00;
      chars.push(0x1100 + Math.floor(x / 588), 0x1161 + Math.floor((x % 588) / 28));
      if (x % 28) chars.push(0x11a7 + (x % 28));
    } else if (inRanges(t.dropped, u)) { /* gone */ }
    else { const d = find(t.decomposed, u); if (d !== undefined) for (const x of d) chars.push(x.codePointAt(0)!); else chars.push(u); }
  }
  const cased = (u: number) => (u < 0x80 ? /[A-Za-z]/.test(String.fromCharCode(u)) : inRanges(t.cased, u));
  const ign = (u: number) => inRanges(t.ignorable, u);
  let out = "", gap = false;
  const push = (u: number) => {
    const word = u < 0x80 ? /[A-Za-z0-9]/.test(String.fromCharCode(u)) : inRanges(t.word, u);
    if (word) { if (gap && out) out += " "; gap = false; out += String.fromCodePoint(u); } else gap = true;
  };
  chars.forEach((u, i) => {
    if (u < 0x80) push(u >= 0x41 && u <= 0x5a ? u + 32 : u);
    else if (u === 0x3a3) {
      let b = i - 1; while (b >= 0 && ign(chars[b])) b--;
      let a = i + 1; while (a < chars.length && ign(chars[a])) a++;
      push((b >= 0 && cased(chars[b])) && !(a < chars.length && cased(chars[a])) ? 0x3c2 : 0x3c3);
    } else {
      const l = find(t.lowered, u);
      if (l !== undefined) for (const x of l) push(x.codePointAt(0)!); else push(u);
    }
  });
  return out ? ` ${out} ` : "";
}

// ---- 2. Fixtures ------------------------------------------------------------------------------

const CLOCK0 = Date.parse("2026-12-22T12:00:00Z");
const H = 3600_000;
let clock = CLOCK0;
const iso = (ms: number) => new Date(ms).toISOString();
const when = (offsetMs: number, withTime = true) => { const s = iso(CLOCK0 + offsetMs); return { date_utc: s.slice(0, 10), time_utc: withTime ? s.slice(11, 16) : "00:00" }; };

interface Ev { off: number; time?: boolean; fixture: string; home?: string; away?: string; status?: string; broadcast?: string; city?: string; country?: string; url?: string; match?: number }
const events = (list: Ev[]) => list.map((e, i) => ({
  match: e.match ?? i + 1, ...when(e.off, e.time !== false), fixture: e.fixture, home_team: e.home ?? "", away_team: e.away ?? "",
  status: e.status ?? "scheduled", broadcast: e.broadcast ?? "", city: e.city ?? "", country: e.country ?? "", url: e.url ?? "https://sporting-events.org/event/x/",
}));

const FILES: Record<string, any> = {
  "premier-league": { competition: "Premier League", events: events([
    { off: 3 * H, fixture: "Everton vs Chelsea", home: "Everton FC", away: "Chelsea", broadcast: "Sky Sports, TNT Sports", city: "Liverpool", country: "England" },
    { off: 3 * H, fixture: "Arsenal vs Tottenham Hotspur", home: "Arsenal FC", away: "Tottenham Hotspur", broadcast: "Sky Sports" },
    { off: 27 * H, fixture: "Manchester United vs Liverpool", home: "Manchester United", away: "Liverpool FC", broadcast: "BBC, ITV, Amazon, Sky, TNT, Premier, Extra" },
    { off: 26 * H, time: false, fixture: "Brighton & Hove Albion vs Fulham FC", home: "Brighton & Hove Albion", away: "Fulham FC" },
    { off: -2 * H, fixture: "Newcastle vs Brentford", home: "Newcastle United", away: "Brentford", status: "completed" },
    { off: -1 * H, fixture: "Wolves vs Leeds", home: "Wolves", away: "Leeds United", status: "live" },
    { off: 30 * H, fixture: "FC vs Aston Villa", home: "FC", away: "Aston Villa" },
    { off: 31 * H, fixture: "Everton vs Everton FC", home: "Everton", away: "Everton FC" },
    { off: 50 * H, fixture: "Crystal Palace vs West Ham", home: "Crystal Palace FC", away: "West Ham United", status: "Postponed!" },
    { off: 51 * H, fixture: "", home: "A", away: "B" },
    { off: -72 * H, fixture: "Too old", home: "Old One", away: "Old Two" },
    { off: 130 * 24 * H, fixture: "Too far", home: "Far One", away: "Far Two" },
    { off: 100 * H, fixture: "Southampton vs Ipswich Town", home: "Southampton", away: "Ipswich Town", status: "finished" },
    { off: 28 * H, fixture: "Burnley vs Sunderland AFC", home: "Burnley", away: "Sunderland AFC" },
  ]) },
  "la-liga": { competition: "La Liga", events: events([
    { off: 27 * H, fixture: "Atlético Madrid vs Real Betis", home: "Atlético Madrid", away: "Real Betis Balompié" },
    { off: 27 * H, fixture: "FC Barcelona vs Sevilla FC", home: "FC Barcelona", away: "Sevilla FC" },
    { off: 29 * H, fixture: "Real Sociedad vs Athletic Club", home: "Real Sociedad", away: "Athletic Club" },
  ]) },
  "champions-league": { competition: "UEFA Champions League", events: events([
    { off: 30 * H, fixture: "Bayern Munich vs Real Madrid", home: "Bayern München", away: "Real Madrid CF" },
    { off: 54 * H, fixture: "Paris vs Inter", home: "Paris Saint-Germain", away: "Internazionale" },
  ]) },
  ipl: { competition: "Indian Premier League", events: events([
    { off: 5 * H, fixture: "Mumbai Indians vs Chennai Super Kings", home: "Mumbai Indians", away: "Chennai Super Kings" },
    { off: 26 * H, time: false, fixture: "Royal Challengers vs Kolkata Knight Riders", home: "Royal Challengers Bengaluru", away: "Kolkata Knight Riders" },
  ]) },
  cricket: { competition: "Cricket", events: events([
    { off: 40 * 24 * H, fixture: "India vs Australia, 1st Test", home: "India", away: "Australia" },
    { off: 41 * 24 * H, fixture: "India vs Australia, 2nd Test", home: "India", away: "Australia" },
    { off: 42 * 24 * H, fixture: "India vs Australia, 3rd Test", home: "India", away: "Australia" },
    { off: 43 * 24 * H, fixture: "India vs Australia, 4th Test", home: "India", away: "Australia" },
  ]) },
  "the-ashes": { competition: "The Ashes", events: events([{ off: 10 * H, fixture: "The Ashes (1st Test)" }, { off: 34 * H, fixture: "The Ashes (2nd Test)" }]) },
  tennis: { competition: "Tennis", events: events([
    { off: 8 * H, fixture: "Australian Open Final" },
    { off: 9 * H, fixture: "Tennis" },
    { off: 10 * H, fixture: "ATP Tour Day 2", home: "", away: "" },
  ]) },
  "formula-1": { competition: "Formula 1", events: events([
    { off: 20 * H, fixture: "Monaco Grand Prix" },
    { off: 26 * H, time: false, fixture: "United States Grand Prix" },
  ]) },
  nba: { competition: "NBA", events: events([
    { off: 6 * H, fixture: "Lakers vs Celtics", home: "Los Angeles Lakers", away: "Boston Celtics" },
    { off: 8 * H, fixture: "Heat vs Knicks", home: "Miami Heat", away: "New York Knicks" },
  ]) },
  snooker: { competition: "Snooker", events: events([{ off: 12 * H, fixture: "Masters Final: O'Sullivan vs Selby", home: "Ronnie O'Sullivan", away: "Mark Selby" }]) },
  nfl: { competition: "NFL", events: events([{ off: 36 * H, time: false, fixture: "Chiefs vs Bills", home: "Kansas City Chiefs", away: "Buffalo Bills" }]) },
  wimbledon: { competition: "", events: events([{ off: 12 * H, fixture: "Wimbledon: Opening day" }]) },
};

let delayMs: Record<string, number> = {};
const fetched: string[] = [];

// ---- 3. The generator -------------------------------------------------------------------------------

const res0 = (b: any) => JSON.stringify({ u: b.updatedAt, l: b.loading, g: b.games.length, ls: b.leagues.map((l: any) => l.id) });

async function main() {
  const tables = foldTables();

  const { initDB, sequelize } = await import("../../../src/db");
  await initDB();
  const { loadSettings, saveSetting } = await import("../../../src/config/settings");
  await loadSettings();
  const stub = async (url: string) => {
    const slug = /\/data\/([^/]+)\.json$/.exec(url)?.[1] ?? "";
    fetched.push(slug);
    if (delayMs[slug]) await new Promise((r) => setTimeout(r, delayMs[slug]));
    if (!FILES[slug]) throw Object.assign(new Error("Request failed with status code 404"), { response: { status: 404 } });
    return { data: JSON.parse(JSON.stringify(FILES[slug])) };
  };
  // Both copies of axios (the ES module and the CommonJS one) in case the code under test loads either.
  const esm: any = (await import("axios")).default;
  const cjs: any = createRequire(import.meta.url)("axios");
  for (const a of [esm, cjs, cjs?.default]) if (a) a.get = stub;
  Date.now = () => clock;
  const sports = await import("../../../src/content/sports");
  const { sportsMessage } = await import("../../../src/infra/sportsOnline");
  const { createJWT } = await import("../../../src/auth/jwt");
  const { User } = await import("../../../src/models/User");
  const { writeChannels, writeGenres, writeEpgCache } = await import("../../../src/infra/storage");
  const { EpgCache } = await import("../../../src/models/EpgCache");
  const { getEpgSnapshot, forEachProgramme, guideEnd } = await import("../../../src/content/epgServe");
  const Hapi = await import("@hapi/hapi");
  const { serverConfig } = await import("../../../src/config/server");
  const { sportsRoutes } = await import("../../../src/routes/sports");
  const server = Hapi.server({ routes: serverConfig.routes });
  server.route(sportsRoutes);

  // Node waits for real timers (500 ms between files, up to 8 s for a first load): run those 20 times
  // faster. Long timers (the hourly one) stay as they are.
  const realSetTimeout = globalThis.setTimeout;
  globalThis.setTimeout = ((fn: any, ms?: number, ...rest: any[]) => realSetTimeout(fn, ms !== undefined && ms < 20_000 ? ms / 20 : ms, ...rest)) as any;

  // -- the real functions, on many inputs --
  const real = (s: string) => sports.norm(s);

  // The tables against the real norm: every character alone, with marks of two orders around it, with
  // sigmas around it, and random strings.
  let checkedAlone = 0;
  const bad: string[] = [];
  const same = (s: string) => { if (tableNorm(tables, s) !== real(s)) { if (bad.length < 20) bad.push(JSON.stringify(s)); } };
  for (let cp = 0; cp <= (process.env.QUICK ? 0x3000 : 0x10ffff); cp++) {
    if (cp >= 0xd800 && cp <= 0xdfff) continue;
    const ch = String.fromCodePoint(cp);
    same(ch);
    same(`a${ch}̴ͅb`);
    same(`aͅ${ch}̴b`);
    same(`Α${ch}Σ`);
    same(`${ch}Σ `);
    same(`ΑΣ${ch}`);
    checkedAlone++;
  }
  if (bad.length) throw new Error(`tables differ from norm: ${bad.join(" ")}`);
  console.log(`tables agree with norm on ${checkedAlone} characters in 6 settings`);

  const sigmaWords = ["ΟΔΟΣ", "ΣΟΦΟΣ", "Σ", "ΑΣ", "ΑΣ ΑΣ", "Σ Α", "ΟΔΟΣ.", "ΑΣ'Σ", "ΑΣ́", "ΑΣ́Α", "Α.Σ.", "ΣΣΣ", "ΑΣΣ", "ΑΣΣΑ", "ΑΣ-ΑΣ", "ΑΣΑΣ", "Α1Σ", "1Σ", "Σ1", "𝚺", "Α𝚺", "ΜΑΡΙΑ ΣΑΣ", "ασς", "ΛΟΓΟΣ ΟΔΟΣ", "ΧΡΌΝΟΣ", "ΊΣΩΣ", "Ὀδυσσεύς", "ΌΣΟΣ ΌΣΟΥ", "ΣΙΣΥΦΟΣ", "ΑΣ‘Σ", "ΑΣ​Σ", "Α­Σ"];
  const pool = [..."abcXYZ019 '&-`!.:,/(){}", ..."éÉñçßøİıſKΩ日本語’‘ﬁ½²＆＇Ａｂ１ΣσςЖй—… ", "́", "̈", "ͅ", "̴", "한", "각", "ᄀ", "ＡＢＣ", "ｱｲｳ", "①", "Ⅳ", "ǅ", "ǆ", "ẞ", "ǰ", "\u{1d400}", "\u{1d6ba}", "\u{1f600}", "\u{10400}", "\u{10428}", " ", " ", "　", "​", "﻿"];
  const randomString = () => Array.from({ length: 1 + Math.floor(rand() * 9) }, () => pick(pool)).join("");
  for (let i = 0; i < 30000; i++) same(randomString());
  for (const w of sigmaWords) same(w);
  if (bad.length) throw new Error(`tables differ from norm on strings: ${bad.join(" ")}`);

  // -- league names, sports and choices --
  const extraSlugs = ["a-b-c", "x", "", "--", "premier-league-darts", "us-open-tennis", "golf-tour", "super-rugby", "mma-fight", "table-tennis-open", "ice-hockey-khl", "esports-lol"];
  const leagueNames = [...sports.CATALOGUE, ...extraSlugs].map((s) => [s, sports.leagueName(s)]);
  const sportOf = [...sports.CATALOGUE, ...extraSlugs].map((s) => [s, sports.leagueName(s), sports.sportOf(s, sports.leagueName(s))] as const);
  const sportOfRows = [...sportOf.map((r) => [r[0], r[1], r[2]]), ...extraSlugs.map((s) => [s, "", sports.sportOf(s, "")]), ["zzz", "Some Cup", sports.sportOf("zzz", "Some Cup")]];
  const choiceInputs: unknown[] = [
    ["cricket", "CRICKET", "../etc", "tennis", 5], "cricket", null, 5, {}, [], ["  Tennis  ", "tennis"], [["cricket"]], [["cricket", "x"]], [null, "cricket"], [{ a: 1 }, "ipl"],
    ["Kabaddi", "kabaddi"], ["premier-league", "premier-league", "la-liga"], sports.CATALOGUE, [...sports.CATALOGUE].reverse(), ["\tipl\n"], ["ipl "], ["﻿ipl"], ["ІPL"], [true, false, "nba"], [["nba"], ["nfl"]], ["NBA", "Nba", "nba"], [1, 2, 3], ["cricket,tennis"], [[["tennis"]]], ["", " "], ["Ａ"],
  ];
  const choices = choiceInputs.map((c) => [c, sports.cleanLeagueChoice(c)]);
  const days = ["7", "7.9", "100", "0", "-3", "", "abc", "0x10", "0X1f", "1e1", "  9 ", "Infinity", "-Infinity", "1_0", "0b11", "0o17", "1e400", ".5", "5.", "+4", "-0", "0x", "0xZ", "1e", "١٢", "\t5\n", "5 ", "5﻿", "1,5", "NaN", "2e0", "45", "46", "1", "0.9", "1.0", "0.0001e4", "00012", "+.5e1", "1e1e1", "- 5", "5 5", "0b2", "9007199254740993", "1e-5", "3.99", "44.9", "45.1"].map((d) => [d, sports.parseDays(d)]);

  // -- norm, needles, live names, matches --
  const accentNames = ["Atlético Madrid", "Real Betis Balompié", "Málaga CF", "São Paulo FC", "Çaykur Rizespor", "Beşiktaş JK", "FC Köln", "Borussia Mönchengladbach", "Fenerbahçe", "Łódź", "Škoda Xanthi", "Örebro SK", "Zürich", "Saint-Étienne", "Paris Saint-Germain", "Inter Milan", "Žalgiris", "Dinamo Zagreb", "Ħamrun Spartans", "Ø", "Æon", "Straße", "İstanbul Başakşehir", "ΠΑΟΚ", "Ολυμπιακός", "Παναθηναϊκός", "Спартак Москва", "ЦСКА", "Динамо", "日本代表", "한국", "عالمي", "Ｆａｔｅ", "ﬁnal", "Ⅳ", "½ Ticket", "ǅungla", "①②", "ｱｲｳ", "Ａ", "ẞ", "Ǆ", "\u{1d400}\u{1d401}", "x́y", "é", "́", "'", "..."];
  const normInputs = [
    ...accentNames, "Atlético  Madrid!", "", " ", "   ", "a", "A-B", "a_b", "a.b", "O'Sullivan", "O’Sullivan", "AT&T", "3-2", "2026/27", "1st ODI: India v West Indies-One-Day International Cricket", "Live: Chelsea at Everton (Live)", "UCL HL 26/27: Lille v Galatasaray", "NBA 26/27: Pistons v Celtics",
    ...sigmaWords, "Hello\tWorld\n", "tab nbsp", "line sep", "zero​width", "soft­hyphen", "emoji \u{1f600} x", "\u{1f600}", "A\u{1d400}B", "a\u{10400}b", "𐐨",
  ];
  while (normInputs.length < 520) normInputs.push(randomString());
  const normRows = normInputs.map((s) => [s, real(s)]);

  const teamPool = ["Everton FC", "Chelsea", "FC Barcelona", "Barcelona FC", "AFC Bournemouth", "AC Milan", "Milan AC", "Sporting CP", "Spartak SC", "SC Freiburg", "FC", "AC", "AB", "Real Madrid CF", "CF Pachuca", "Atlético Madrid", "Atletico Madrid", "Málaga", "Paris Saint-Germain", "PSG", "Bayern München", "Bayern Munich", "Manchester United", "Man United", "Wolves", "Leeds United", "FC FC", "AC AC", "afc afc", "fc x fc", "ac fc", "sc cf", "Sc Cf Sc", "  Everton   FC  ", "EVERTON", "everton", "Ｅverton", "Aston Villa", "Villa", "St. Pauli", "1. FC Köln", "1860 München", "FK Žalgiris", "Dínamo", "O'Sullivan", "Ronnie O’Sullivan", "ΠΑΟΚ", "Ολυμπιακός", "Ab", "Abc", "", " ", "-", "FC-", "ACF Fiorentina", "CFR Cluj", "Rangers FC", "The New Saints", "TNS"];
  const titlePool = ["The Ashes (1st Test)", "Tennis", "United States Grand Prix", "Monaco Grand Prix", "Wimbledon: Opening day", "A B", "A", "", " ", "!!", "Australian Open Final", "Masters Final: O'Sullivan vs Selby", "Ａｕｓｔｒａｌｉａｎ Open", "Straße Cup", "1st Test", "x́ y", "Üb Üb"];
  const needleRows: unknown[] = [];
  for (const a of teamPool) for (const b of [pick(teamPool), pick(teamPool), pick(teamPool)]) {
    const g = { home: a, away: b, title: pick(titlePool) };
    needleRows.push([g, sports.needlesOf(g)]);
  }
  for (const t of titlePool) { const g = { home: "", away: "", title: t }; needleRows.push([g, sports.needlesOf(g)]); const h = { home: "Everton", away: "", title: t }; needleRows.push([h, sports.needlesOf(h)]); }

  const NOT_LIVE_WORDS = ["highlights", "highlight", "hl", "replay", "repeat", "preview", "review", "rewind", "classic", "classics", "magazine", "reaction", "recap", "best of", "goals", "countdown", "build up", "extra"];
  const liveInputs: string[] = [];
  for (const w of NOT_LIVE_WORDS) liveInputs.push(`Premier League ${w}: Everton v Chelsea`, `${w} Everton v Chelsea`, `Everton v Chelsea ${w}`, `Everton v Chelsea (${w.toUpperCase()})`, `Everton v Chelsea-${w}`, `Everton v Chelsea ${w}s`, `Everton v Chelsea x${w}`);
  liveInputs.push("Live: Everton v Chelsea", "EPL HL 26/27: Everton v Chelsea", "Evertonians v Chelseafc", "Replayed", "", " ", "!", "Best  of the day", "Goals Goals", "Extra time", "Extras", "Rewinding", "Classical", "Atlético Madrid v Málaga", "Résumé", "Live", "Hl", "H L", "Chelsea v Everton Live", "Atlético Madrid v Real Betis balompié", "FC Barcelona v Sevilla FC (Repeat)", "Goal", "Highlight", "Preview Show", "Review of the week", "Magazine: weekly", "Countdown to kick-off", "BUILD UP: Everton v Chelsea", "Build-up", "Classics: Everton v Chelsea 1999", "Recap\u00a0of the day", "Reaction: Everton v Chelsea");
  const liveRows = liveInputs.map((n) => [n, sports.liveName(n)]);

  const gamePool = [
    { home: "Everton FC", away: "Chelsea", title: "Everton vs Chelsea" }, { home: "Arsenal FC", away: "Tottenham Hotspur", title: "x" }, { home: "Atlético Madrid", away: "Real Betis Balompié", title: "x" },
    { home: "FC Barcelona", away: "Sevilla FC", title: "x" }, { home: "Los Angeles Lakers", away: "Boston Celtics", title: "x" }, { home: "", away: "", title: "The Ashes (1st Test)" }, { home: "", away: "", title: "Monaco Grand Prix" },
    { home: "", away: "", title: "Australian Open Final" }, { home: "Bayern München", away: "Real Madrid CF", title: "x" }, { home: "Brighton & Hove Albion", away: "Fulham FC", title: "x" }, { home: "Paris Saint-Germain", away: "Internazionale", title: "x" }, { home: "Ronnie O'Sullivan", away: "Mark Selby", title: "x" },
  ];
  const needleSets = gamePool.map((g) => sports.needlesOf(g)!);
  const teamOf = (set: string[], i: number) => set[i % set.length].trim();
  const matchRows: [number, string, boolean][] = [];
  const addMatch = (set: number, name: string) => matchRows.push([set, name, sports.programmeMatches(name, needleSets[set])]);
  needleSets.forEach((set, i) => {
    const a = teamOf(set, 0), b = teamOf(set, 1);
    const up = (s: string) => s.toUpperCase();
    const plain = [`${a} v ${b}`, `Live: ${a} v ${b}`, `${b} at ${a}`, `${up(a)} vs ${up(b)} (Live)`, `Premier League - ${a} v ${b}`, `${a} v ${b} - Live`, `${a}-${b}`, `${b} ${a}`, `${a} & ${b}`, `${a}. ${b}.`, `Live ${a}`, `${b} only`, `${a} v Someone`, `Someone v ${b}`, `${a.slice(0, -1)} v ${b}`, `${a}s v ${b}`, `x${a} v ${b}`, `${a} v ${b}x`, `${a}${b}`, `${a} ${b}`, `${a.replace(/e/g, "é")} v ${b.replace(/a/g, "á")}`, ""];
    for (const n of plain) addMatch(i, n);
    for (const w of NOT_LIVE_WORDS.slice(0, 8)) addMatch(i, `${a} v ${b} ${w}`);
    for (const w of ["Highlights", "Replay", "Preview", "Extra"]) addMatch(i, `${w}: ${a} v ${b}`);
  });
  for (let i = 0; i < 80; i++) addMatch(i % needleSets.length, `${pick(accentNames)} ${pick(["v", "vs", "at", "-"])} ${pick(accentNames)}`);
  needleSets.forEach((set, i) => { for (const n of [...liveInputs.slice(0, 40)]) addMatch(i, n); });
  const hits = matchRows.filter((r) => r[2]).length;
  if (hits < 100 || matchRows.length - hits < 100) throw new Error(`matches: ${hits} hits of ${matchRows.length}`);

  // -- the games read from the guide --
  const NOW_SEC = Math.floor(CLOCK0 / 1000);
  const P = (ch: string, name: string, offH: number, hours = 2): [string, string, number, number] => [ch, name, NOW_SEC + Math.round(offH * 3600), NOW_SEC + Math.round((offH + hours) * 3600)];
  interface GCase { name: string; sports: string[]; now: number; programmes: [string, string, number, number][] }
  const ALL = ["Cricket", "Kabaddi", "Volleyball", "Badminton", "Wrestling", "Ice hockey", "Field hockey", "Basketball", "American football", "Baseball", "Rugby", "Darts and snooker", "Combat sports", "Football", "Tennis", "Golf", "Motorsport"];
  const hand: GCase[] = [
    { name: "ODI on two channels, one airing later", sports: ["Cricket"], now: NOW_SEC, programmes: [P("1", "1st ODI: India v West Indies-One-Day International Cricket", 1, 4), P("2", "1st ODI: India v West Indies-One-Day International Cricket", 1, 4), P("1", "1st ODI: India v West Indies-One-Day International Cricket", 11, 4), P("3", "Cricket Highlights", 0.1), P("4", "2026: Final: India vs New Zealand-ICC Men's T20 Cricket World Cup", 0.2)] },
    { name: "a replayed title airs more than three times", sports: ["Cricket"], now: NOW_SEC, programmes: [0, 1, 2, 3].map((i) => P("5", "4th T20: India vs West Indies-T20 Cricket", i * 5.5)) },
    { name: "Live exempts a title from the airing limit", sports: ["Cricket"], now: NOW_SEC, programmes: [0, 1, 2, 3, 4].map((i) => P("5", "Live: 4th T20: India vs West Indies-T20 Cricket", i * 5.5)) },
    { name: "a match in progress", sports: ["Cricket"], now: NOW_SEC, programmes: [P("6", "Live: Australia v England - The Ashes 1st Test Cricket", -1, 8)] },
    { name: "a match that has ended is dropped", sports: ["Cricket"], now: NOW_SEC, programmes: [P("6", "Australia v England Cricket", -5, 4), P("6", "Pakistan v Sri Lanka Cricket", -5, 5.01)] },
    { name: "football by its words", sports: ["Football"], now: NOW_SEC, programmes: [P("7", "Premier League: Everton v Chelsea", 0.1), P("8", "Chelsea at Everton - Live Football", 0.1), P("9", "Football Special", 1), P("9", "La Liga: Real Madrid vs. Barcelona", 3), P("9", "Live Serie A: Roma vs. Genoa", 4)] },
    { name: "the same sides within three hours are one game", sports: ["Football"], now: NOW_SEC, programmes: [P("7", "Premier League: Everton v Chelsea", 2), P("8", "Everton FC v Chelsea FC - Football", 3.5), P("9", "Everton v Chelsea Football", 6)] },
    { name: "sides in another order still merge", sports: ["Basketball"], now: NOW_SEC, programmes: [P("1", "NBA 26/27: Pistons v Celtics", 2), P("2", "NBA Celtics vs. Pistons", 3), P("3", "NBA: Heat at Knicks", 3)] },
    { name: "tennis needs Live", sports: ["Tennis"], now: NOW_SEC, programmes: [P("1", "Tennis: Australian Open Day 3", 1), P("2", "Live Tennis: Australian Open Final", 2), P("3", "ATP Live - Doha Semi", 3)] },
    { name: "golf and motorsport sessions", sports: ["Golf", "Motorsport"], now: NOW_SEC, programmes: [P("1", "Live: PGA Tour Round 2", 1), P("2", "PGA Tour Round 3", 2), P("3", "Formula 1: Monaco Grand Prix - Race", 3), P("4", "F1 Qualifying: Monaco", 4), P("5", "MotoGP Sprint", 5), P("6", "MotoGP Preview", 6), P("7", "WRC Rally Highlights", 7), P("8", "Formula 1: Practice 1", 8), P("9", "NASCAR Qualifying", 9), P("9", "F2 Feature Race", 10)] },
    { name: "teams without the league word", sports: ["Baseball", "Ice hockey", "Basketball", "American football"], now: NOW_SEC, programmes: [P("1", "Brewers at Dodgers", 1), P("2", "Toronto Raptors vs. New York Knicks", 2), P("3", "Bruins v Maple Leafs", 3), P("4", "Chiefs v Arrows", 4), P("5", "Teen Titans Go! Vs. Teen Titans", 5), P("6", "Dolphins v Badgers", 6), P("7", "Packers at Bears", 7), P("8", "Rangers v Rangers", 8), P("9", "Heat Jazz", 9), P("9", "Heat v Jazz", 9.5)] },
    { name: "old seasons and archive years", sports: ["Basketball", "Football"], now: NOW_SEC, programmes: [P("1", "NBA 13/14: Spurs v Heat", 1), P("2", "NBA 2013-14: Spurs v Heat", 1), P("3", "NBA 26/27: Spurs v Heat", 1), P("4", "NBA 25-26 Spurs v Heat", 1), P("5", "NBA 10 12 Spurs v Heat", 1), P("6", "2019: Final: Football Liverpool v Spurs", 1), P("7", "1999 Football Man Utd v Bayern", 1), P("8", "Football 24/25 Roma v Lazio", 1)] },
    { name: "competition and title are split as the guide writes them", sports: ["Football", "Cricket", "Rugby", "Baseball"], now: NOW_SEC, programmes: [P("1", "ISL 2026-27 MD 1 - Bengaluru FC vs Chennaiyin FC", 1), P("2", "Live: - Football: Roma v Genoa", 2), P("3", "Rugby: Hamilton Tiger-Cats v Edmonton Elks - Live", 3), P("4", "Live – Cricket: India v Pakistan", 4), P("5", "LIVE:Cricket India v Nepal-T20 Cricket", 5), P("6", "Football - Final: Roma vs Genoa-Serie A Football", 6), P("7", "Livelihood Football: a v b", 7), P("8", "  Live   Football Roma v Genoa  ", 8), P("9", "MLB: Yankees v Mets-Major League Baseball", 9), P("10", "Football Roma v Genoa -x y", 10), P("11", "Football: Roma v Genoa - Serie A", 11)] },
    { name: "names with accents, emoji and long text", sports: ["Football"], now: NOW_SEC, programmes: [P("1", "Football: Atlético v Málaga", 1), P("2", "Football: \u{1f600} v \u{1f60e}", 2), P("3", `Football: ${"é".repeat(170)} v b`, 3), P("4", `Football Roma v Genoa ${"x".repeat(150)}`, 4), P("5", "Football: Roma v Genoa", 5), P("5", "Football: Roma v Genoa", 5.1)] },
    { name: "airings ten minutes apart are one showing; later ones are ignored", sports: ["Football"], now: NOW_SEC, programmes: [P("1", "Football Roma v Genoa", 1), P("2", "Football Roma v Genoa", 1 + 600 / 3600), P("3", "Football Roma v Genoa", 1 + 601 / 3600), P("4", "Football Roma v Genoa", 1 + 1200 / 3600)] },
    { name: "more than six channels", sports: ["Football"], now: NOW_SEC, programmes: Array.from({ length: 9 }, (_, i) => P(String(i + 1), "Football Roma v Genoa", 1)) },
    { name: "wrestling, badminton, kabaddi, volleyball, field hockey", sports: ["Wrestling", "Badminton", "Kabaddi", "Volleyball", "Field hockey"], now: NOW_SEC, programmes: [P("1", "WWE Raw Live", 1), P("2", "WWE SmackDown", 2), P("3", "BWF Live: Denmark Open", 3), P("4", "PKL: Bengaluru Bulls vs Tamil Thalaivas", 4), P("5", "VNL: Brazil v Japan Volleyball", 5), P("6", "Hockey India League: Delhi v Punjab", 6), P("7", "Field Hockey: India v Spain", 7)] },
    { name: "a sport the viewer does not follow, and none at all", sports: ["Golf"], now: NOW_SEC, programmes: [P("1", "Football Roma v Genoa", 1), P("2", "Live Golf: Open Day 1", 2)] },
    { name: "no sports", sports: [], now: NOW_SEC, programmes: [P("1", "Football Roma v Genoa", 1)] },
    { name: "an unknown sport", sports: ["Curling", "Football"], now: NOW_SEC, programmes: [P("1", "Football Roma v Genoa", 1)] },
    { name: "darts, rugby and fights", sports: ["Darts and snooker", "Rugby", "Combat sports"], now: NOW_SEC, programmes: [P("1", "PDC Darts: Smith v Price", 1), P("2", "Snooker: O'Sullivan v Selby", 2), P("3", "Six Nations: Wales v Ireland", 3), P("4", "UFC Fight Night: Jones v Miocic", 4), P("5", "Boxing: Fury vs Usyk - Live", 5), P("6", "Super Rugby: Blues v Crusaders", 6), P("7", "Rugby sevens: Fiji v NZ", 7)] },
    { name: "skipped words", sports: ["Football", "Cricket"], now: NOW_SEC, programmes: ["Football Magazine: Roma v Genoa", "Football Roma v Genoa Documentary", "Football Studio: Roma v Genoa", "Football Roma v Genoa Post Match", "Football Roma v Genoa Pre Race", "Football Legends: Roma v Genoa", "Football Show Roma v Genoa", "Cricket Mini: India v Nepal", "Cricket Magic Moments India v Nepal", "Cricket Talk India v Nepal", "Football Films Roma v Genoa", "Football Roma v Genoa Wonder", "Football Weekly Roma v Genoa", "Football News Roma v Genoa", "Football Roma v Genoa Inside"].map((n, i) => P(String(i), n, 1 + i * 0.01)) },
  ];
  const fuzzPool = {
    sport: ["Football", "Cricket", "NBA", "NHL", "MLB", "NFL", "Tennis", "Golf", "Formula 1", "MotoGP", "Rugby", "Darts", "UFC", "ODI", "T20", "IPL", "WWE", "Kabaddi", "Badminton", "Premier League", "La Liga", "Serie A", "Champions League", "Hockey"],
    team: ["Everton", "Chelsea", "India", "Australia", "Lakers", "Celtics", "Bruins", "Maple Leafs", "Dodgers", "Yankees", "Chiefs", "Bills", "Roma", "Genoa", "Atlético", "Málaga", "Heat", "Jazz", "Rangers", "Giants", "Kings", "Jets", "Panthers", "FC Porto", "AC Milan", "Sporting CP", "Ｅverton", "Real Madrid CF"],
    sep: [" v ", " vs ", " vs. ", " at ", " - ", " & ", " V ", " VS ", " v. "],
    pre: ["", "", "Live: ", "Live - ", "LIVE ", "Live – ", "2026: ", "NBA 26/27: ", "ISL 2026-27 MD 1 - ", "Highlights: ", "Final: ", "Day 2 - "],
    post: ["", "", "", " - Live", " (Live)", "-One-Day International Cricket", "-T20 Cricket", " Highlights", " Replay", " Day 1", " 13/14", " 2019", " show", " Live from the Garden"],
  };
  const fuzzName = () => `${pick(fuzzPool.pre)}${chance(0.7) ? pick(fuzzPool.sport) + " " : ""}${pick(fuzzPool.team)}${pick(fuzzPool.sep)}${pick(fuzzPool.team)}${pick(fuzzPool.post)}`;
  const fuzz: GCase[] = Array.from({ length: 16 }, (_, k) => {
    const programmes: [string, string, number, number][] = [];
    for (let i = 0; i < 30; i++) {
      const name = fuzzName();
      const airings = chance(0.15) ? 1 + Math.floor(rand() * 5) : 1;
      for (let a = 0; a < airings; a++) programmes.push(P(String(1 + Math.floor(rand() * 12)), name, -2 + rand() * 20 + a * (chance(0.5) ? 0.05 : 5), 0.5 + rand() * 3));
    }
    return { name: `generated ${k + 1}`, sports: k % 4 === 0 ? ALL : [...new Set(Array.from({ length: 1 + Math.floor(rand() * 4) }, () => pick(ALL)))], now: NOW_SEC + Math.floor(rand() * 3) * 3600, programmes };
  });
  const guideGames = [...hand, ...fuzz].map((c) => {
    const progs = c.programmes.map(([channelId, name, start, stop]) => ({ channelId, name, start, stop }));
    const games = sports.guideGamesFrom(progs, c.sports, c.now).map((g: any) => ({ id: g.id, title: g.title, competition: g.competition, sport: g.sport, date: g.date, start: g.start, end: g.end, channels: g.channels }));
    return { name: c.name, sports: c.sports, now: c.now, programmes: c.programmes, games };
  });
  const guideTotal = guideGames.reduce((n, c) => n + c.games.length, 0);
  if (guideTotal < 40) throw new Error(`only ${guideTotal} guide games`);

  // -- whole answers --
  await saveSetting("sportsLeagues", ["cricket", "ipl", "tennis", "premier-league", "formula-1", "nba"]);
  const users: Record<string, number> = {};
  const makeUser = async (key: string, preferences: unknown) => {
    const u = await User.create({ email: `${key}@example.invalid`, name: key, role: "user", preferences } as any);
    users[key] = u.id;
  };
  await makeUser("plain", null);
  await makeUser("foot", { sportsLeagues: ["Premier-League", "la-liga", "champions-league", "la-liga"], theme: "classic" });
  await makeUser("cricket", { sportsLeagues: ["cricket", "ipl", "the-ashes"] });
  await makeUser("f1", { sportsLeagues: ["formula-1", "motogp"] });
  await makeUser("guide", { sportsLeagues: ["kabaddi", "wrestling", "badminton", "volleyball", "field-hockey"] });
  await makeUser("tennis", { sportsLeagues: ["tennis", "wimbledon"] });
  await makeUser("bad", { sportsLeagues: "cricket" });
  await makeUser("empty", { sportsLeagues: [] });
  await makeUser("us", { sportsLeagues: ["nba", "nfl", "mlb", "nhl-ice-hockey", "ice-hockey"] });
  await makeUser("broken", { sportsLeagues: ["bundesliga"] });
  await makeUser("snooker", { sportsLeagues: ["snooker"] });
  await makeUser("many", { sportsLeagues: sports.CATALOGUE.slice(0, 30) });
  const token = (key: string) => createJWT({ userId: users[key], email: `${key}@example.invalid`, role: "user" });
  const prefsOf = async (key: string): Promise<string | null> => {
    const rows = (await sequelize.query("SELECT preferences FROM users WHERE id = ?", { replacements: [users[key]] }))[0] as any[];
    return rows[0]?.preferences ?? null;
  };

  // The channels: 6 is in a replays group, 3 is named in the admin's list later.
  await writeGenres([{ id: "900", title: "SPORTS REPLAYS", number: 1, alias: "", censored: 0 }, { id: "901", title: "SPORTS", number: 2, alias: "", censored: 0 }], "channel", undefined);
  await writeChannels(Array.from({ length: 16 }, (_, i) => ({ id: String(i + 1), name: `Channel ${["One", "Two", "Three", "Four", "Five", "Six", "Seven", "Eight", "Nine", "Ten", "Eleven", "Twelve", "Thirteen", "Fourteen", "Fifteen", "Sixteen"][i]}`, cmd: "x", logo: "", tv_genre_id: i + 1 === 6 ? "900" : "901", censored: "0", number: i + 1 })), undefined);

  const messages: string[] = [];
  const messageIndex = (m: unknown) => { const s = JSON.stringify(m); let i = messages.indexOf(s); if (i < 0) { i = messages.length; messages.push(s); } return i; };
  const currentMessage = async () => sportsMessage(sports.sportsSnapshot(), (await sports.sportsSkippedChannels()).sort());

  const guides: unknown[] = [];
  let guideIdx: number | null = null;
  const setGuide = async (spec: { programmes: [string, string, number, number][] } | null, stale = false) => {
    await EpgCache.destroy({ where: {} });
    if (spec) {
      const data: Record<string, unknown[]> = {};
      for (const [ch, name, start, stop] of spec.programmes) (data[ch] ??= []).push({ name, start_timestamp: String(start), stop_timestamp: String(stop) });
      await writeEpgCache({ timestamp: new Date(clock - (stale ? 13 * H : 60_000)), data }, undefined);
    }
    const snap = await getEpgSnapshot();
    if (!snap) { guideIdx = null; return; }
    const byChannel = new Map<string, [string, number, number][]>();
    await forEachProgramme(snap, 0, 2 ** 32 - 1, (id, name, start, stop) => { if (!byChannel.has(id)) byChannel.set(id, []); byChannel.get(id)!.push([name, start, stop]); });
    guides.push({ rowKey: snap.rowKey, end: guideEnd(snap), channels: [...byChannel.entries()] });
    guideIdx = guides.length - 1;
  };

  const cases: unknown[] = [];
  const ask = async (name: string, url: string, user: string | null, at: number) => {
    clock = at;
    const prefs = user ? await prefsOf(user) : null;
    let chosen: string[] | null = null;
    if (prefs) { const c = sports.cleanLeagueChoice(JSON.parse(prefs)?.sportsLeagues); chosen = c && c.length ? c : null; }
    const slugs = chosen ?? sports.configuredLeagues();
    const snapBefore = sports.sportsSnapshot();
    const waits = snapBefore.updatedAt === 0 || snapBefore.settingsChanged || slugs.some((s) => !snapBefore.leagues.some((l) => l.slug === s));
    const before = messageIndex(await currentMessage());
    // The guide the route will see: none when the stored one is stale or missing.
    const res = await server.inject({ method: "GET", url, headers: user ? { authorization: `Bearer ${token(user)}` } : {} });
    if (res.statusCode !== 200) throw new Error(`${name}: ${res.statusCode} ${res.payload}`);
    const after = messageIndex(await currentMessage());
    const body = JSON.parse(res.payload);
    cases.push({ name, url, preferences: prefs, now: at, guide: body.guide ? guideIdx : null, before, after, waits, body: res.payload, cacheControl: res.headers["cache-control"] });
    return body;
  };
  const plain = "/api/v2/sports";

  // Nothing loaded yet: the first request waits up to 8 s and answers while the slow file is still coming.
  delayMs = { snooker: 9000 };
  const first = await ask("first request waits 8 s for a slow league and answers loading", plain + "?days=30", "snooker", CLOCK0);
  if (!first.loading) throw new Error(`expected loading: ${JSON.stringify(fetched)} ${res0(first)}`);
  delayMs = {};
  await ask("the load has finished: the slow league is there", plain, "snooker", CLOCK0 + 5000);
  await ask("no guide stored: games, no channels", plain, null, CLOCK0 + 6000);
  await ask("no guide, a viewer's leagues", plain + "?days=3", "foot", CLOCK0 + 7000);

  await setGuide({ programmes: [
    P("1", "Sports Update", -1, 2), P("1", "Live: Premier League - Everton v Chelsea", 3, 2), P("2", "Premier League Highlights: Everton v Chelsea", 3, 2), P("3", "Chelsea at Everton - Live", 2 + 50 / 60, 2),
    P("4", "Arsenal v Tottenham", 3, 2), P("5", "Arsenal v Tottenham Hotspur Live", 3, 2), P("6", "Everton v Chelsea", 3, 2),
    P("7", "Atletico Madrid v Real Betis", 26.9, 2), P("7", "Barcelona v Sevilla", 26.9, 2), P("2", "Real Sociedad v Athletic Club - Live", 29, 2),
    P("8", "Mumbai Indians v Chennai Super Kings - IPL", 5, 4), P("8", "Mumbai Indians v Chennai Super Kings - IPL", 29, 4),
    P("9", "1st ODI: India v West Indies-One-Day International Cricket", 6, 8), P("10", "NBA 26/27: Lakers v Celtics", 6, 3), P("10", "NBA Heat v Knicks", 8, 3),
    P("11", "Live Tennis: Australian Open Final", 8, 3), P("11", "Tennis Highlights", 9, 1),
    P("12", "United States Grand Prix", 26, 2), P("13", "Monaco Grand Prix - Race", 19.5, 2.5), P("14", "Brighton & Hove Albion v Fulham FC", 26, 2),
    P("15", "PKL: Bengaluru Bulls vs Tamil Thalaivas", 4, 2), P("15", "WWE Raw Live", 5, 3), P("15", "BWF Live: Denmark Open", 9, 3),
    P("1", "Wolves v Leeds Live", -1.25, 2), P("2", "Manchester United v Liverpool Highlights", 27, 1), P("3", "Live: Australia v England - The Ashes 1st Test Cricket", 9.5, 8),
    P("4", "News", 0, 1), P("5", "Cartoon Time", 0, 1), P("1", "Live: Bayern Munich v Real Madrid - Champions League", 29.9, 2), P("1", "Burnley v Sunderland", 28, 2),
    P("9", "India v Australia Cricket", 40 * 24, 3),
  ] });
  await ask("a guide stored: the strict matches", plain, null, CLOCK0 + 8000);
  await ask("a viewer of football", plain + "?days=3", "foot", CLOCK0 + 9000);
  await ask("a viewer of cricket", plain, "cricket", CLOCK0 + 10_000);
  await ask("tennis", plain + "?days=2", "tennis", CLOCK0 + 11_000);
  await ask("a viewer with leagues the guide alone covers", plain, "guide", CLOCK0 + 12_000);
  await ask("US sports", plain + "?days=45", "us", CLOCK0 + 13_000);
  await ask("a league not loaded yet waits for it (and a file that is not there)", plain, "f1", CLOCK0 + 14_000);
  await ask("the same viewer again: the missing file is tried again", plain + "?days=1", "f1", CLOCK0 + 15_000);
  await ask("a league whose file always fails", plain, "broken", CLOCK0 + 16_000);
  await ask("a choice that is not a list", plain + "?days=abc", "bad", CLOCK0 + 17_000);
  await ask("an empty choice is the admin's", plain + "?days=0", "empty", CLOCK0 + 18_000);
  await ask("days with a fraction", plain + "?days=2.7", null, CLOCK0 + 19_000);
  await ask("days in hex", plain + "?days=0x5", "foot", CLOCK0 + 20_000);
  await ask("days past the limit", plain + "?days=999", null, CLOCK0 + 21_000);
  await ask("days with an unrelated query", plain + "?x=1&days=4&y=", "cricket", CLOCK0 + 22_000);
  await ask("a league with nothing in the window shows its next games", plain + "?days=5", "cricket", CLOCK0 + 23_000);
  await ask("30 leagues are cut to 20", plain, "many", CLOCK0 + 24_000);
  // Half an hour later, the same hour: the matches are the ones made at the first look.
  await ask("30 minutes later, same hour", plain, "foot", CLOCK0 + 30 * 60_000);
  await ask("30 minutes later, a viewer's own leagues", plain, "us", CLOCK0 + 30 * 60_000 + 1000);
  // The next hour: matched again; the game of 13:00 is on.
  await ask("two hours later: games under way", plain + "?days=3", "foot", CLOCK0 + 2 * H + 5 * 60_000);
  await ask("two hours later: cricket", plain, "cricket", CLOCK0 + 2 * H + 6 * 60_000);
  await ask("four hours later, the guide still the same", plain + "?days=2", null, CLOCK0 + 4 * H + 20 * 60_000);
  await ask("7 hours later: kick-offs passed", plain, "foot", CLOCK0 + 7 * H + 20 * 60_000);

  // The admin's changes.
  await saveSetting("sportsExcludedChannels", ["  CHANNEL  three ", "", "channel|five"]);
  await ask("a channel named in the admin's list is not used", plain + "?days=3", "foot", CLOCK0 + 7 * H + 21 * 60_000);
  await ask("and for a viewer without a choice", plain, null, CLOCK0 + 7 * H + 22 * 60_000);
  await saveSetting("sportsExcludedChannels", []);
  await saveSetting("sportsLeagues", ["la-liga", "champions-league", "nfl", "wimbledon"]);
  await ask("the admin changed the leagues: the next request loads them", plain, null, CLOCK0 + 7 * H + 23 * 60_000);
  await ask("their games", plain + "?days=10", "empty", CLOCK0 + 7 * H + 24 * 60_000);

  // Another guide, one that ends sooner, and then none and a stale one.
  clock = CLOCK0 + 8 * H;
  await setGuide({ programmes: [P("1", "Live: Real Sociedad v Athletic Club", 21.1 - 8, 2), P("2", "Football Roma v Genoa", 5 - 8, 2), P("3", "Live - Atlético Madrid v Real Betis", 19 - 8, 2), P("4", "Bayern v Real Madrid", 22 - 8, 2), P("5", "Formula 1 Race", 25 - 8, 2)] });
  await ask("a newer guide that ends sooner", plain + "?days=3", "foot", CLOCK0 + 8 * H + 60_000);
  await ask("a newer guide, the admin's leagues", plain, null, CLOCK0 + 8 * H + 2 * 60_000);
  await setGuide(null);
  await ask("the guide is gone", plain, "foot", CLOCK0 + 8 * H + 3 * 60_000);
  clock = CLOCK0 + 8 * H;
  await setGuide({ programmes: [P("1", "Live: Real Sociedad v Athletic Club", 14, 2)] }, true);
  await ask("a guide older than 12 hours is not used", plain, "foot", CLOCK0 + 8 * H + 4 * 60_000);

  if (cases.length < 30) throw new Error(`only ${cases.length} answers`);
  const withGuide = (cases as any[]).filter((c) => c.guide !== null).length;
  if (withGuide < 15) throw new Error(`only ${withGuide} answers with a guide`);

  // The leagues route.
  const leaguesBodies: unknown[] = [];
  for (const user of [null, "foot", "many"]) {
    const res = await server.inject({ method: "GET", url: "/api/v2/sports/leagues", headers: user ? { authorization: `Bearer ${token(user)}` } : {} });
    if (res.statusCode !== 200) throw new Error(`leagues ${res.statusCode}`);
    leaguesBodies.push({ user, preferences: user ? await prefsOf(user) : null, configured: sports.configuredLeagues(), body: res.payload });
  }

  // The leagues of a message are mostly the same from one to the next: kept once.
  const leaguePool: string[] = [];
  const messageRows = messages.map((m) => {
    const parsed = JSON.parse(m);
    const leaguesJson = JSON.stringify(parsed.leagues);
    let at = leaguePool.indexOf(leaguesJson);
    if (at < 0) { at = leaguePool.length; leaguePool.push(leaguesJson); }
    return { ...parsed, leagues: at };
  });
  const matchers = {
    catalogue: sports.CATALOGUE, leagueNames, sportOf: sportOfRows, choices, days,
    norm: normRows, needles: needleRows, liveNames: liveRows, needleSets, matches: matchRows, guideGames,
  };
  const answers = { messages: messageRows, pool: leaguePool.map((l) => JSON.parse(l)), guides, cases, leaguesBodies };
  let size = 0;
  for (const [file, data] of [["sports.json", matchers], ["sports-answers.json", answers]] as const) {
    const target = path.join(here, file);
    fs.writeFileSync(target, JSON.stringify(data) + "\n");
    const bytes = fs.statSync(target).size;
    console.log(`${file}: ${bytes} bytes`);
    if (bytes > 400 * 1024) throw new Error(`${file} too big: ${bytes}`);
    size += bytes;
  }
  console.log(`norm ${normRows.length}, needles ${needleRows.length}, live names ${liveRows.length}, matches ${matchRows.length} (${hits} hits), guide cases ${guideGames.length} (${guideTotal} games), answers ${cases.length} (${withGuide} with a guide), messages ${messages.length}, guides ${guides.length}`);
}

main().then(() => process.exit(0), (e) => { console.error(e); process.exit(1); });
