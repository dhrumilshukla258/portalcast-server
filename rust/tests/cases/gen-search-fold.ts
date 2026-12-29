// Writes rust/crates/base/src/search_fold.in and rust/tests/cases/search-fold.json: what searchIndex.ts
// normalizeText makes of each character beyond ASCII (accents off, full-width forms, ligatures),
// and of whole names, so rust/crates/catalog/src/catalog_search.rs normalize() gives the same.
// The table holds a character's own part of the result, before runs of spaces are joined; one that
// only breaks a word (" ") is left out. A test of random strings covers what neighbours could do.
// Run: node scripts/in-temp.mjs rust/tests/cases/gen-search-fold.ts
import fs from "fs";
import path from "path";
import { normalizeText } from "../../../src/content/searchIndex";

const here = path.dirname(new URL(import.meta.url).pathname.replace(/^\/([A-Za-z]:)/, "$1"));
const rust = (s: string) => JSON.stringify(s);
const lines: string[] = [];
const kept: number[] = [];
for (let cp = 0x80; cp <= 0x10ffff; cp++) {
  if (cp >= 0xd800 && cp <= 0xdfff) continue;
  // Between two letters, so its own spaces survive the trim.
  const part = normalizeText(`x${String.fromCodePoint(cp)}x`).slice(1, -1);
  if (part === " ") continue;
  lines.push(`(0x${cp.toString(16)}, ${rust(part)}),`);
  kept.push(cp);
}
fs.writeFileSync(path.join(here, "..", "..", "crates", "base", "src", "search_fold.in"), `&[\n${lines.join("\n")}\n]\n`);

let seed = 0x5eed2026;
const rand = () => { seed = (seed + 0x6d2b79f5) | 0; let t = Math.imul(seed ^ (seed >>> 15), 1 | seed); t = (t + Math.imul(t ^ (t >>> 7), 61 | t)) ^ t; return ((t ^ (t >>> 14)) >>> 0) / 4294967296; };
const pick = <T,>(a: T[]): T => a[Math.floor(rand() * a.length)];
const ASCII = [..."abcXYZ019 '&-`!."];
const OTHER = [..."éÉñçßøİıſKΩ日本語’‘ﬁ½²＆＇Ａｂ１्́̈҃ेहिन्दी한국ΣσςЖй—… ​\u{1d400}\u{1f600}"];
const names = [
  "Amélie", "Pokémon: Détective Pikachu", "Señorita", "Dragon Café", "Don’t Look Up", "L’Été", "Ｆａｔｅ", "ﬁnal", "Ⅳ", "½ Ticket", "Straße", "İstanbul", "日本語", "हिन्दी", "Æon Flux", "Łódź", "Björk & Co", "＆", "＇s", "áb", "́", "é", "", "’",
  ...Array.from({ length: 2500 }, () => Array.from({ length: 1 + Math.floor(rand() * 9) }, () => (rand() < 0.5 ? pick(ASCII) : rand() < 0.8 ? pick(OTHER) : String.fromCodePoint(pick(kept)))).join("")),
];
fs.writeFileSync(path.join(here, "search-fold.json"), JSON.stringify(names.map((n) => [n, normalizeText(n)])) + "\n");
console.log(`${lines.length} characters, ${names.length} names`);
