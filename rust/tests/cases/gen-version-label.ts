// Writes rust/tests/cases/version-label.json: what content/versionLabel.ts iptvVersionLabel gives
// for a name, a category name and a measured label, with the default word lists and with one
// portal's changes (content/titleWords.ts). Names: hand-written ones for the label's cases, then
// names put together at random (fixed seed) from the lists' words, separators and tags. Each case
// is [name, category, measured, label, original language] (null: not given). rust/crates/base/src/title_clean.rs must give the same.
// Run: node scripts/in-temp.mjs rust/tests/cases/gen-version-label.ts
import fs from "fs";
import path from "path";
import { setTitleWordEdits, defaultTitleWords, type TitleWordEdits } from "../../../src/content/titleClean";
import { iptvVersionLabel } from "../../../src/content/versionLabel";

const here = path.dirname(new URL(import.meta.url).pathname.replace(/^\/([A-Za-z]:)/, "$1"));

const NOTED = [
  "Movie Eng Dub", "Movie - Eng Dub", "Movie (Eng Dub)", "Movie [English Dub]", "Movie - Eng Sub", "Movie (Eng Sub)",
  "Movie - Eng Subbed", "Movie - English Subtitled", "Movie - Hindi Dub ESub", "Movie - Hindi Dub", "Movie [Hindi Dubbed] 1080p",
  "Movie - Dual Audio", "Movie Dual Audio 720p", "Movie - DualAudio HD", "Movie (Hindi + Tamil)", "Movie - Tamil", "Movie - Telugu 4K",
  "Movie [Malayalam] HD", "Movie - Kannada", "Movie - Bangla", "Movie - Punjabi 1080p", "Movie - Marathi", "Movie - Gujarati",
  "Movie - Korean Sub", "Movie - Korean - English Sub", "Movie - Japanese (Eng Sub)", "Movie - Urdu", "Movie - Spanish",
  "Movie - French Dub", "The German Lesson - DUBBED", "The German Lesson", "Narco Sub", "Narco Sub - Hindi",
  "Movie 4K", "Movie 4k 4K 4K", "Movie HD hd Hd", "Movie UHD HDR HDR10", "Movie 1080p 720p 1080P", "Movie BluRay Blu-Ray BLURAY",
  "Movie WEB-DL WEBDL WEBRip", "Movie CAM HDTS TS", "Movie - hindi", "Movie - HINDI 4K", "Movie - tamil hd",
  "Movie", "A Plain Title", "Zee5 : Show", "Colors : Show - Hindi", "Ben 10 - Hin", "Title - Ben", "Title (Tam) HD",
  "Title Eng Sub Hindi", "Title - Hindi Eng Sub", "Title - Eng Sub English", "Title - English Sub", "Title - Hindi Sub",
  "Title - Tamil Sub Tamil", "Title [Tam Sub]", "Title - Natok", "Show Web Series 2020", "Title - Multi Audio", "Title - TriAudio",
  "Title  -  Hindi  Dub", "Title - Eng  Dub", "Zoë Ünïcode - Hindi", "日本 映画 - Japanese", "tab\there - Hindi", "line\nbreak - Hindi",
  "nbsp - Dual Audio", "Dual Audio - 4K", "- Hindi", "-", "(", "[", "", " ", "HD", "Hindi", "Eng Sub",
  "Miſsion HD", "Kelvin K HD",
];

let seed = 0x7e5a9c11;
const rand = () => {
  seed |= 0; seed = (seed + 0x6d2b79f5) | 0;
  let t = Math.imul(seed ^ (seed >>> 15), 1 | seed);
  t = (t + Math.imul(t ^ (t >>> 7), 61 | t)) ^ t;
  return ((t ^ (t >>> 14)) >>> 0) / 4294967296;
};
const pick = <T>(xs: T[]): T => xs[Math.floor(rand() * xs.length)];

const defaults = defaultTitleWords();
const spellings = defaults.languages.flatMap((l) => l.spellings);
const WORDS = ["The", "Love", "Story", "Raja", "Ben", "Mal", "Sun", "Star", "Pt", "Kan", "Om", "Dil", "Sub", "Zee", "Max", "Life", "Gold", "A", "Of", "Night", "German", "Series", "Dub", "Tv", "Eng"];
const SEPS = [" ", " ", " - ", " - ", " (", ") ", " [", "] ", ", ", " / ", "_", " – ", "  ", " | ", " : "];
const caseOf = (w: string) => { const r = rand(); return r < 0.3 ? w.toUpperCase() : r < 0.6 ? w.charAt(0).toUpperCase() + w.slice(1) : w.toLowerCase(); };
const SUBS = ["Sub", "Subbed", "Subtitled", "sub", "SUB", "ESub"];

function randomName(): string {
  const parts: string[] = [];
  if (rand() < 0.15) parts.push(caseOf(pick(defaults.channels)) + pick([" : ", " | ", ": "]));
  const n = 1 + Math.floor(rand() * 3);
  for (let i = 0; i < n; i++) {
    parts.push(caseOf(pick(WORDS)));
    if (i < n - 1) parts.push(" ");
  }
  const tags = Math.floor(rand() * 4);
  for (let i = 0; i < tags; i++) {
    parts.push(pick(SEPS));
    const r = rand();
    if (r < 0.35) parts.push(caseOf(pick(spellings)));
    else if (r < 0.5) parts.push(caseOf(pick(spellings)) + pick([" ", "  "]) + pick(SUBS));
    else parts.push(caseOf(pick(defaults.tags)));
    if (rand() < 0.15) parts.push(pick([")", "]"]));
  }
  if (rand() < 0.1) parts.push(" " + String(1950 + Math.floor(rand() * 80)));
  return parts.join("");
}

const CATEGORIES: (string | undefined)[] = [
  "Hindi | Dubbed", "Tamil", "English 4K", "Multi Audio", "Netflix", "", undefined, undefined, "South Indian (Hindi Dub)",
  "Punjabi / Pakistani", "hindi | dubbed", "HINDI | DUBBED", "TAMIL", "english 4k", "Telugu | Movies", "Malayalam", "Kannada HD",
  "Bangla", "Marathi Movies", "Gujarati", "ENGLISH SUB", "Korean | English Sub", "Hindi Eng Dub", "Eng Dub", "Urdu | Drama",
  "Bollywood", "Hollywood 1080p", "Web Series", "Turkish Drama", "Anime", "Kids", "Ben 10", "Spanish | Movies", "French",
];
const MEASURED: (string | undefined)[] = [undefined, undefined, "", "1080p", "4K"];

const pool: { name: string; category: string | undefined; measured: string | undefined }[] = [];
for (const name of NOTED) pool.push({ name, category: pick(CATEGORIES), measured: pick(MEASURED) });
// Every hand-written name also with no category and nothing measured, and with each of the other signals.
for (const name of NOTED) pool.push({ name, category: undefined, measured: undefined }, { name, category: "KIDS | MOVIES", measured: undefined }, { name, category: "SOUTH | DUBBED", measured: "1080p" }, { name, category: "Kids Dubbed", measured: undefined }, { name, category: "Hindi | Dubbed", measured: "1080p" });
while (pool.length < 1500) pool.push({ name: randomName(), category: pick(CATEGORIES), measured: pick(MEASURED) });

// A title's original language: chosen by place, so that the names above stay what they were.
const ORIGINALS = ["en", null, "hi", "xx", "", "EN", "tr", "zz", "ko"];
const originalOf = (i: number) => ORIGINALS[i % ORIGINALS.length];

const EDITS: { label: string; edits: TitleWordEdits | null; count: number }[] = [
  { label: "defaults", edits: null, count: 1500 },
  {
    label: "changed",
    edits: {
      languages: { add: [{ spelling: "nep", language: "Nepali" }, { spelling: "hindi dubbed", language: "Hindi" }, { spelling: "tam", language: "Tamil" }], remove: ["ben", "mal", "english"] },
      tags: { add: ["remux", "hq", "s.e.", "dub (hd)"], remove: ["hd", "dual audio", "blu-ray", "dub"] },
      channels: { add: ["Zing Plus", "Hum"], remove: ["star", "zee tv", "colors", "mtv"] },
    },
    count: 600,
  },
  { label: "emptied", edits: { languages: { add: [], remove: spellings }, tags: { add: [], remove: defaults.tags }, channels: { add: [], remove: defaults.channels } }, count: 300 },
];

// Words in other scripts, in any case: which letters are the same is Node's to say ("ß" and "ẞ", "ı" and "I" are not).
const FOREIGN = ["türkçe", "i\u0307ngilizce", "xрусx", "ελληνικός", "aßa", "xıx", "عربي", "русский"];
const foreignPool = FOREIGN.flatMap((w) => [w, w.toUpperCase(), w.replace("ß", "ẞ").replace("ı", "I").replace("i\u0307", "İ")]).flatMap((w) => [
  { name: `Movie - ${w}`, category: undefined, measured: undefined }, { name: `Movie (${w} Sub) hdмакс`, category: undefined, measured: undefined },
  { name: `Movie - Hindi x${w}x HDМАКС`, category: undefined, measured: undefined }, { name: "Movie", category: `${w} | Дом`, measured: "4K" }, { name: "Movie", category: `TV ${w}HD`, measured: undefined },
]);
EDITS.push({ label: "other scripts", edits: { languages: { add: FOREIGN.map((spelling, i) => ({ spelling, language: `Язык ${i}` })), remove: [] }, tags: { add: ["hdмакс"], remove: [] } }, count: foreignPool.length });

const sets = EDITS.map(({ label, edits, count }) => {
  setTitleWordEdits(edits);
  const cases = (label === "other scripts" ? foreignPool : pool.slice(0, count)).map(({ name, category, measured }, i) => [
    name, category ?? null, measured ?? null, iptvVersionLabel(name, category, measured, originalOf(i)), originalOf(i),
  ]);
  return { label, edits, cases };
});
setTitleWordEdits(null);

fs.writeFileSync(path.join(here, "version-label.json"), JSON.stringify({ sets }) + "\n");
console.log(`version-label.json: ${sets.map((s) => `${s.label} ${s.cases.length}`).join(", ")}`);
process.exit(0);
