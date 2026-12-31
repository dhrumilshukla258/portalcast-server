// The language names of Node's Intl.DisplayNames as tables for Rust (rust/crates/base/src/language_names.rs):
// language_names.in (codes of three letters) and language_tags.in (what a tag like "pt-BR" adds).
// Written by gen-local-titles.ts.
import fs from "fs";
import path from "path";

const names = new Intl.DisplayNames(["en"], { type: "language" });
const letters = [..."abcdefghijklmnopqrstuvwxyz"];
const of = (code: string): string => names.of(code) ?? code;
const hasName = (code: string): boolean => of(code).toLowerCase() !== code;
const row = (...texts: string[]): string => `(${texts.map((t) => JSON.stringify(t)).join(", ")}),`;
/** What stands in the brackets after a language without a name: a region's or a script's name. */
const added = (code: string): string => /^xx \((.*)\)$/.exec(of(`xx-${code}`))?.[1] ?? code;

/** Writes both tables into `dir`; how many names of three letters there are. */
export function writeLanguageNames(dir: string): number {
  const pairs = letters.flatMap((a) => letters.map((b) => a + b));
  const three = pairs.flatMap((p) => letters.map((c) => p + c)).filter(hasName);
  fs.writeFileSync(path.join(dir, "language_names.in"), `&[\n${three.map((c) => `    ${row(c, of(c))}`).join("\n")}\n]\n`);

  const numbers = Array.from({ length: 1000 }, (_, i) => String(i).padStart(3, "0"));
  const regions = [...numbers, ...pairs].filter((c) => added(c).toLowerCase() !== c);
  const scripts = pairs.flatMap((a) => pairs.map((b) => a + b)).filter((c) => added(c).toLowerCase() !== c);
  const languages = [...pairs.filter(hasName), ...three].sort();
  // The name before the brackets, and what stands first in them, where it is not the language's own name.
  const bases: string[][] = [];
  const whole: string[][] = [];
  for (const code of languages) {
    const m = /^(.*) \((?:(.*), )?Unknown Region\)$/.exec(of(`${code}-zz`));
    if (!m) throw new Error(`no rule for ${code}`);
    if (m[1] !== of(code) || m[2]) {
      bases.push([code, m[1], m[2] ?? ""]);
      continue;
    }
    // Tags with a name of their own ("Brazilian Portuguese").
    for (const more of [...regions.filter((r) => r.length === 2), "419", "001", "150", ...scripts]) {
      const name = of(`${code}-${more}`);
      if (name !== `${m[1]} (${added(more)})`) whole.push([`${code}-${more}`, name]);
    }
  }
  whole.sort((a, b) => (a[0] < b[0] ? -1 : 1));
  const table = (rows: string[][]): string => `&[\n${rows.map((r) => `        ${row(...r)}`).join("\n")}\n    ]`;
  fs.writeFileSync(
    path.join(dir, "language_tags.in"),
    `Tags {\n    regions: ${table(regions.map((c) => [c, added(c)]))},\n    scripts: ${table(scripts.map((c) => [c, added(c)]))},\n    bases: ${table(bases)},\n    whole: ${table(whole)},\n}\n`,
  );
  return three.length;
}
