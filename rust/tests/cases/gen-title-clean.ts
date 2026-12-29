// Writes rust/tests/cases/title-clean.json: what content/titleClean.ts stripReleaseNoise and
// routes/stalkerV2/shared.ts withTitleKey (title_key, clean_name) give for names, with the
// default word lists and with one portal's changes (content/titleWords.ts). Names: the cases
// the code's own notes mention, then names put together at random (fixed seed) from the lists'
// words, channel names, separators and years; and changes and names in other scripts, with the
// letters Node takes for one another in any case. rust/crates/base/src/title_clean.rs must give the same.
// Run: node scripts/in-temp.mjs rust/tests/cases/gen-title-clean.ts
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

// Changed words in other scripts, as Admin keeps them (titleWords.ts cleanEdits: lowercase, but a channel as typed).
// "\b" knows ASCII letters only, so many of these words are found only beside one: whatever Node makes of it.
const FOREIGN: TitleWordEdits = {
  languages: {
    add: [
      { spelling: "türkçe", language: "Türkçe" }, { spelling: "türkçe dublaj", language: "Türkçe" }, { spelling: "i\u0307ngilizce", language: "İngilizce" },
      { spelling: "altyazılı", language: "Altyazılı" }, { spelling: "русский", language: "Русский" }, { spelling: "рус", language: "Русский" },
      { spelling: "عربي", language: "العربية" }, { spelling: "ελληνικός", language: "Ελληνικά" }, { spelling: "çek", language: "Çekçe" },
      { spelling: "xрусx", language: "Русский" }, { spelling: "aßa", language: "Deutsch" },
    ],
    remove: ["ben", "español"],
  },
  tags: { add: ["dublé", "vоstfr", "altyazı", "xıx", "xi\u0307x", "großx", "дубляж", "مدبلج", "hdماكس", "a\u03c9a", "eåe", "sıfır", "4kа", "日本hd"], remove: ["dual audio", "качество"] },
  channels: { add: ["İz TV", "Şok Kanal", "ışık tv", "Первый Канал", "ТНТ", "قناة الحياة", "Straße", "TV Ελλάς"], remove: ["star", "перец"] },
};
const recased = (w: string) => { const r = rand(); return r < 0.35 ? w.toUpperCase() : r < 0.5 ? w.charAt(0).toUpperCase() + w.slice(1) : r < 0.6 ? w.toLowerCase() : w; };
const foreignWords = [...FOREIGN.languages!.add!.map((a) => a.spelling), ...FOREIGN.tags!.add!, "xIx", "xİx", "GROẞX", "AẞA", "A\u2126A", "E\u212bE", "SIFIR", "SİFİR", "İNGİLİZCE", "ingilizce", "TÜRKÇE", "ΕΛΛΗΝΙΚΌΣ", "ελληνικόσ"];
const foreignChannels = [...FOREIGN.channels!.add!, "iz tv", "İZ TV", "i\u0307z tv", "IŞIK TV", "STRASSE", "STRAẞE", "первый  канал"];
const FOREIGN_TITLES = ["Dağlar", "Işıklı Yol", "İnce", "Дом у Реки", "ГОРОД", "بيت الجبل", "Το Σπίτι", "Größe", "Night", "Raja", "Ben"];
const foreignNames: { name: string; year: string }[] = [];
for (const w of [...foreignWords, ...foreignChannels]) {
  for (const name of [w, `Dağ ${w}`, `Night - ${w}`, `Night (${w})`, `Night a${w}a`, `${w} : Дом`, `${w}: Night HD`, `${w} Night`, `Night ${w} Sub`, `Night (${w} HD)`]) foreignNames.push({ name, year: "" });
}
for (let i = 0; i < 600; i++) {
  let name = rand() < 0.3 ? recased(pick(foreignChannels)) + pick([" : ", "|", ": ", " - ", " "]) : "";
  const n = 1 + Math.floor(rand() * 4);
  for (let k = 0; k < n; k++) {
    const r = rand();
    name += recased(r < 0.4 ? pick(FOREIGN_TITLES) : r < 0.85 ? pick(foreignWords) : pick(defaults.tags)) + (k < n - 1 || rand() < 0.3 ? pick(SEPS) : "");
  }
  foreignNames.push({ name, year: rand() < 0.2 ? "2016" : "" });
}
// Names with these two are the caller's to leave to Node (title_clean.rs exact).
const isRead = ({ name }: { name: string }) => !/[\u017f\u212a]/.test(name);
EDITS.push({ label: "other scripts", edits: FOREIGN, count: foreignNames.length });

/** The letters beyond ASCII that a pattern with `i` and no `u` takes for one another, asked of Node's own engine. */
function letters() {
  const seen = new Set<string>();
  const same: string[] = [];
  let all = "";
  for (let i = 0x80; i < 0x10000; i++) if (i < 0xd800 || i > 0xdfff) all += String.fromCharCode(i);
  for (const c of all) {
    if (seen.has(c) || (c.toLowerCase() === c && c.toUpperCase() === c)) continue;
    const group = all.match(new RegExp(c, "gi"))!.join("");
    for (const x of group) seen.add(x);
    if (group.length > 1) same.push(group);
  }
  const alone = [..."ıİßẞŉſ\u212a\u212b\u2126ϴᾳᾼﬁعربي日"].filter((c) => all.match(new RegExp(c, "gi"))!.length === 1);
  return { same, alone };
}

const sets = EDITS.map(({ label, edits, count }) => {
  setTitleWordEdits(edits);
  const out = (edits === FOREIGN ? foreignNames.filter(isRead) : names.slice(0, count)).map(({ name, year }) => {
    const item = withTitleKey({ name, year });
    return { name, year, stripped: stripReleaseNoise(name), key: item.title_key, clean: item.clean_name };
  });
  return { label, edits, names: out };
});
// The same two, for stripReleaseNoise alone, which takes every name.
const ODD = ["\u017faga", "Mi\u017f\u017fion HD", "Night \u017f HD", "HD\u017f Night", "Night (HD\u017f)", "Night - Hind\u017f", "\u212aing 4\u212a", "Night 4K \u212a", "\u212a", "\u017f", "\u017feason 1 : HD", "Hum\u017f TV : Night", "TV\u212a : Night HD", "Night dua\u017f audio", "Night WEB-\u017f 1080p", "Night MULTI\u017f", "Night \u017fub", "Night (\u017fub)", "\u212aORSAN KOR\u017fAN Hindi", "Night \u212aannada", "Night Kannada \u212a", "[\u017f] Night"];
const odd = ["defaults", "other scripts"].flatMap((set) => {
  setTitleWordEdits(EDITS.find((e) => e.label === set)!.edits);
  return ODD.map((name) => ({ set, name, stripped: stripReleaseNoise(name) }));
});
setTitleWordEdits(null);

fs.writeFileSync(path.join(here, "title-clean.json"), JSON.stringify({ sets, letters: letters(), odd }, null, 1) + "\n");
console.log(`title-clean.json: ${sets.map((s) => `${s.label} ${s.names.length}`).join(", ")}`);
process.exit(0);
