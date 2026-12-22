// Writes rust/tests/cases/title-clean.json: what content/titleClean.ts stripReleaseNoise and
// routes/stalkerV2/shared.ts withTitleKey (title_key, clean_name) give for names, with the
// default word lists and with one portal's changes (content/titleWords.ts). Names: the cases
// the code's own notes mention, then names put together at random (fixed seed) from the lists'
// words, channel names, separators and years. rust/crates/base/src/title_clean.rs must give the same.
// Run: npx tsx rust/tests/cases/gen-title-clean.ts
import fs from "fs";
import path from "path";
import { setTitleWordEdits, stripReleaseNoise, defaultTitleWords, type TitleWordEdits } from "../../../src/content/titleClean";
import { withTitleKey } from "../../../src/routes/stalkerV2/shared";

const here = path.dirname(new URL(import.meta.url).pathname.replace(/^\/([A-Za-z]:)/, "$1"));

const NOTED = [
  "Star Wars : The Clone Wars", "Colors of Love", "Dangal - Telugu", "Dangal - 2016", "Colors - Mal", "Gemini - (ES)",
  "Maal - Tamil HD", "Sunrise", "Colorsplash", "Starship Troopers", "Ben 10: Alien Force", "Bigga Than Ben", "PT Sir",
  "Kan Kan Men Bhagwan", "Rosa Morena PT", "Title - Ben", "Title (Tam)", "Title Mal HD", "Narco Sub", "Movie Eng Sub",
  "Movie Hindi Dub", "Movie South Dubbed", "Kim's Convenience 2016", "Blade Runner 2049", "Maternal Instinct - Turkish",
  "Turkish Drama : Hercai", "The Turkish Detective", "Web Series : Abc", "Zee5 : Manemagalu", "Udaya Tv : Madumagalu",
  "Zee5 : 2019", "Zee5 :", "Colors Marathi Swamini", "Star Vijay SPB Oru Kaaviyam", "Maa", "Maa 4K", "Gemini HD",
  "Star - Tamil", "Bangla", "German", "Untold", "Murdaugh Murders: Deadly Dynasty", "Murdaugh Murders Deadly Dynasty",
  "The German Lesson - DUBBED", "Pot Luck 4K CC", "ABC Hindi", "ABC Tamil 4K", "abc hin", "abc 4k hindi", "Title -",
  "Title ()", "Title (ES)", "Hum : Dil", "Play Entertainment  Tv : Show", "Sony Liv | X", "& TV : Bhabi", "and tv: Bhabi",
  "  spaced   name  ", "Zoë Ünïcode - Hindi", "日本 映画 (2020)", "Ελληνικά ΣΟΦΟΣ - HD", "tab\there", "line\nbreak : x",
  " nbsp HD ", "﻿BOM Title - Hin", "nel\u0085x HD", "Ab-Cd_2016", "Name (2016)", "Name [2016]",
  "Name_-2016", "2016", "(2016)", "Year 1999 Story 1999", "x", "-", ":", "|", ",", "HD", "Hin", "Title: Subtitle : HD",
  "Mission Impossible HDRip", "Show Blu-Ray", "Show BluRay", "Show WEB-DL", "Show WEBDL", "Show Dual Audio", "Show DualAudio",
  "Show Natok", "Show Web Series", "Show Webseries", "MTV Roadies", "MTV: Roadies", "BBC : Planet Earth", "Untold UK : Case",
  "Zee TV Kundali", "Sony SAB Taarak", "Life OK Show", "Har Pal Geo Drama", "HarPalGeo: X", "Urdu Tv Show : Y",
];

// A small fixed-seed generator (mulberry32), so the file is the same every run.
let seed = 0x5eed1234;
const rand = () => {
  seed |= 0; seed = (seed + 0x6d2b79f5) | 0;
  let t = Math.imul(seed ^ (seed >>> 15), 1 | seed);
  t = (t + Math.imul(t ^ (t >>> 7), 61 | t)) ^ t;
  return ((t ^ (t >>> 14)) >>> 0) / 4294967296;
};
const pick = <T>(xs: T[]): T => xs[Math.floor(rand() * xs.length)];

const defaults = defaultTitleWords();
const spellings = defaults.languages.flatMap((l) => l.spellings);
const WORDS = ["The", "Love", "Story", "Raja", "Ben", "Mal", "Sun", "Star", "Pt", "Kan", "Om", "Dil", "Sub", "Zee", "Max", "Life", "Gold", "A", "Of", "Night", "Turkish", "Series", "Dub", "Tv"];
const SEPS = [" ", " ", " ", " - ", " : ", " | ", " (", ") ", " [", "] ", ", ", " / ", "_", " – ", "  "];
const caseOf = (w: string) => { const r = rand(); return r < 0.3 ? w.toUpperCase() : r < 0.6 ? w.charAt(0).toUpperCase() + w.slice(1) : w.toLowerCase(); };

function randomName(): string {
  const parts: string[] = [];
  if (rand() < 0.25) parts.push(caseOf(pick(defaults.channels)) + pick([" : ", " | ", ": ", " - ", " ", ":"]));
  const n = 1 + Math.floor(rand() * 4);
  for (let i = 0; i < n; i++) {
    const r = rand();
    parts.push(r < 0.55 ? caseOf(pick(WORDS)) : r < 0.75 ? caseOf(pick(spellings)) : r < 0.92 ? caseOf(pick(defaults.tags)) : String(1950 + Math.floor(rand() * 80)));
    if (i < n - 1 || rand() < 0.3) parts.push(pick(SEPS));
  }
  return parts.join("");
}

const names: { name: string; year: string }[] = [];
for (const name of NOTED) names.push({ name, year: "" }, { name, year: "2016" });
for (let i = 0; i < 4000; i++) {
  const name = randomName();
  const m = name.match(/(19|20)\d\d/);
  const r = rand();
  names.push({ name, year: r < 0.4 && m ? m[0] : r < 0.6 ? String(1990 + Math.floor(rand() * 35)) : r < 0.7 ? "2016-05-01" : "" });
}

const EDITS: { label: string; edits: TitleWordEdits | null; count: number }[] = [
  { label: "defaults", edits: null, count: names.length },
  {
    label: "changed",
    edits: {
      languages: { add: [{ spelling: "nep", language: "Nepali" }, { spelling: "hindi dubbed", language: "Hindi" }, { spelling: "tam", language: "Tamil" }], remove: ["ben", "mal", "english"] },
      tags: { add: ["remux", "hq", "s.e.", "dub (hd)"], remove: ["hd", "dual audio", "blu-ray", "dub"] },
      channels: { add: ["Zing Plus", "Hum"], remove: ["star", "zee tv", "colors", "mtv"] },
    },
    count: 1500,
  },
  { label: "emptied", edits: { languages: { add: [], remove: spellings }, tags: { add: [], remove: defaults.tags }, channels: { add: [], remove: defaults.channels } }, count: 600 },
];

const sets = EDITS.map(({ label, edits, count }) => {
  setTitleWordEdits(edits);
  const out = names.slice(0, count).map(({ name, year }) => {
    const item = withTitleKey({ name, year });
    return { name, year, stripped: stripReleaseNoise(name), key: item.title_key, clean: item.clean_name };
  });
  return { label, edits, names: out };
});
setTitleWordEdits(null);

fs.writeFileSync(path.join(here, "title-clean.json"), JSON.stringify({ sets }, null, 1) + "\n");
console.log(`title-clean.json: ${sets.map((s) => `${s.label} ${s.names.length}`).join(", ")}`);
process.exit(0);
