// Writes rust/crates/base/src/channel_order.txt, the table rust/crates/base/src/channel_order.rs orders channel names with
// as `a.localeCompare(b)` does (ICU's root collation, which English uses), and
// rust/tests/cases/channel-order.json, names in Node's order for its test.
//
// Nothing is copied from a standard's data files: every weight is found by comparing with
// Intl.Collator at its three levels (base letters, accents, case), and the table is then checked
// against it on random texts, here, before it is written. Characters that cannot be described this
// way are left out: a list with one goes to Node.
//
// A line of the table is a character and its elements: `code element,element`, all numbers in base
// 36, sorted by code (each code as the distance from the one before). An element is `p`, `p.s` or
// `p.s.t`: the letter, the accent (left out: 1, none) and the case (left out: 1, the plainest).
// `p` 0: an accent alone. A leading `<` marks characters that change what follows them, `>` ones that change what is before
// them (one of each side by side is not described), `!` marks (two side by side are not either).
// A character that counts for nothing has no elements. The first line holds the first letter weight
// of the Chinese characters U+4E00 to U+9FFF, which come after everything else; the second line their
// order, as runs of codes: the distance of a run's first from the end of the run before, and its length
// when it is not 1.
//
// Run: node scripts/in-temp.mjs rust/tests/cases/gen-channel-order.ts (about a minute; again when Node's ICU moves)
import fs from "fs";
import path from "path";

const here = path.dirname(new URL(import.meta.url).pathname.replace(/^\/([A-Za-z]:)/, "$1"));
type Compare = (a: string, b: string) => number;
const at = (sensitivity: "base" | "accent" | "variant"): Compare => new Intl.Collator("en", { sensitivity }).compare;
const LETTERS = at("base"), ACCENTS = at("accent"), ALL = at("variant");

/** Latin, Greek, Cyrillic, Hebrew, Arabic, the Indian scripts, Hangul's parts, signs and symbols, kana, wide and styled letters, emoji. */
const RANGES = [
  [0x00, 0x52f], [0x590, 0x6ff], [0x900, 0xdff], [0x1100, 0x1112], [0x1161, 0x1175], [0x11a8, 0x11c2],
  [0x1d00, 0x1d7f], [0x1e00, 0x1eff], [0x2000, 0x27bf], [0x2b00, 0x2bff], [0x3000, 0x30ff], [0xfb00, 0xfb06],
  [0xfe00, 0xfe0f], [0xfe70, 0xff9f], [0xffe0, 0xffef], [0x1d400, 0x1d7ff], [0x1f100, 0x1f1ff], [0x1f300, 0x1faff],
];
const HAN = [0x4e00, 0x9fff];
const han = Array.from({ length: HAN[1] - HAN[0] + 1 }, (_, i) => HAN[0] + i).sort((a, b) => LETTERS(String.fromCodePoint(a), String.fromCodePoint(b)));
const hanPlace = new Map(han.map((c, i) => [c, i]));
const LAST = "\uffff"; // the highest letter weight

type Element = [p: number, s: number, t: number];
const ignored: string[] = [], marks: string[] = [], rest: string[] = [];
for (const [from, to] of RANGES) for (let c = from; c <= to; c++) {
  const s = String.fromCodePoint(c);
  if (/\p{Cn}|\p{Cs}/u.test(s) || /\p{Script=Han}/u.test(s.normalize("NFKD")) || s === "\u3006" || s === "\u303c") continue; // the last two: words in kana
  (ALL(s, "") === 0 ? ignored : LETTERS(s, "") === 0 ? marks : rest).push(s);
}
rest.sort((a, b) => LETTERS(a, b) || ALL(a, b) || (a < b ? -1 : 1));

// ---- letters: one weight each, or a row of others' ----
const singles: string[] = [];
const letters = new Map<string, number[]>();
const rows: string[] = [];
for (const c of rest) {
  const last = singles.at(-1);
  if (last !== undefined && LETTERS(last, c) === 0) letters.set(c, [singles.length - 1]);
  // Below its neighbour followed by the highest letter: it begins with that neighbour.
  else if (last !== undefined && LETTERS(c, last + LAST) < 0) rows.push(c);
  else { singles.push(c); letters.set(c, [singles.length - 1]); }
}
for (const c of rows) {
  const row: number[] = [];
  for (let text = ""; row.length < 20;) {
    let low = -1, high = singles.length;
    while (high - low > 1) {
      const mid = (low + high) >> 1;
      if (LETTERS(text + singles[mid], c) <= 0) low = mid; else high = mid;
    }
    if (low < 0) break;
    row.push(low);
    text += singles[low];
    if (LETTERS(text, c) === 0) { letters.set(c, row); break; }
    if (LETTERS(c, text + LAST) >= 0) break;
  }
}

// ---- accents: a rank per mark; what is no known mark gets a weight between two ----
const STEP = 16;
const accents: string[][] = [];
for (const m of [...marks].sort((a, b) => ALL(a, b) || (a < b ? -1 : 1))) {
  if ([...m.normalize("NFD")].length > 1) continue;
  const last = accents.at(-1);
  if (last && ACCENTS(last[0], m) === 0) last.push(m); else accents.push([m]);
}
const accentWeight = (i: number) => (i + 2) * STEP;
type Part = { text: string; p: number; s: number };
const parts = new Map<string, Part[]>();
const between = new Map<string, { c: string; slot: number; at: number }[]>();
for (const [c, row] of letters) {
  const base = row.map((p): Part => ({ text: singles[p], p: p + 1, s: 1 }));
  const same = (list: Part[]) => ACCENTS(list.map((x) => x.text).join(""), c) === 0;
  const mark = (i: number): Part => ({ text: accents[i][0], p: 0, s: accentWeight(i) });
  if (same(base)) { parts.set(c, base); continue; }
  const own = [...c.normalize("NFD")].slice(1).map((m) => accents.findIndex((a) => a.includes(m)));
  if (row.length === 1 && own.length && own.every((i) => i >= 0) && same([...base, ...own.map(mark)])) { parts.set(c, [...base, ...own.map(mark)]); continue; }
  let found: Part[] | undefined;
  for (let i = 1; i <= base.length && !found; i++) for (let m = 0; m < accents.length && !found; m++) {
    const list = [...base.slice(0, i), mark(m), ...base.slice(i)];
    if (same(list)) found = list;
  }
  if (found) { parts.set(c, found); continue; }
  if (own.length) continue; // from its parts, below
  // After its first letter, above this many of the marks.
  const slot = accents.filter((a) => ACCENTS(base[0].text + a[0] + base.slice(1).map((x) => x.text).join(""), c) < 0).length;
  const key = row.join();
  (between.get(key) ?? between.set(key, []).get(key)!).push({ c, slot, at: 1 });
}
for (const [key, list] of between) {
  list.sort((a, b) => ACCENTS(a.c, b.c));
  const row = key.split(",").map(Number);
  let more = 0;
  list.forEach((x, i) => {
    more = i > 0 && list[i - 1].slot === x.slot ? more + (ACCENTS(list[i - 1].c, x.c) === 0 ? 0 : 1) : 1;
    const base = row.map((p): Part => ({ text: singles[p], p: p + 1, s: 1 }));
    parts.set(x.c, [base[0], { text: "", p: 0, s: (x.slot + 1) * STEP + more }, ...base.slice(1)]);
  });
}

// ---- case and form: a rank among the characters that are otherwise the same ----
const elements = new Map<string, Element[]>();
const forms = new Map<number, string[][]>(); // p -> groups of equal characters, lowest first
for (const [c, list] of parts) if (list.length === 1) (forms.get(list[0].p) ?? forms.set(list[0].p, []).get(list[0].p)!).push([c]);
for (const [p, list] of forms) {
  list.sort((a, b) => ALL(a[0], b[0]) || (a[0] < b[0] ? -1 : 1));
  const groups: string[][] = [];
  for (const [c] of list) if (groups.length && ALL(groups.at(-1)![0], c) === 0) groups.at(-1)!.push(c); else groups.push([c]);
  forms.set(p, groups);
  groups.forEach((g, i) => g.forEach((c) => elements.set(c, [[p, 1, i * STEP + 1]])));
}
const markForms = accents.map((a) => {
  const groups: string[][] = [];
  for (const m of a) if (groups.length && ALL(groups.at(-1)![0], m) === 0) groups.at(-1)!.push(m); else groups.push([m]);
  return groups;
});
markForms.forEach((groups, i) => groups.forEach((g, k) => g.forEach((m) => elements.set(m, [[0, accentWeight(i), k * STEP + 1]]))));
const odd = new Map<string, { c: string; list: Part[]; ts: number[]; i: number }[]>();
for (const [c, list] of parts) {
  if (list.length === 1) continue;
  const options = list.map((x) => (x.p ? forms.get(x.p)! : x.text ? markForms[(x.s / STEP) - 2] : [[""]]).map((g) => g[0]));
  const unknown = list.some((x) => !x.text); // nothing to compare its case with but its like
  const texts = options.map((o) => o[0]), ts = list.map(() => 1);
  let stopped = -1;
  if (!unknown) for (let i = 0; i < list.length && stopped < 0; i++) {
    options[i].forEach((o, k) => {
      if (ALL([...texts.slice(0, i), o, ...texts.slice(i + 1)].join(""), c) <= 0) ts[i] = k * STEP + 1;
    });
    texts[i] = options[i][(ts[i] - 1) / STEP];
    const most = [...texts.slice(0, i + 1), ...options.slice(i + 1).map((o) => o.at(-1)!)].join("");
    if (ALL(c, most) > 0) stopped = i;
  }
  if (!unknown && ALL(texts.join(""), c) === 0) { elements.set(c, list.map((x, i) => [x.p, x.s, ts[i]])); continue; }
  const i = unknown ? 0 : stopped < 0 ? list.length - 1 : stopped;
  const key = JSON.stringify([list.map((x) => [x.p, x.s]), ts.slice(0, i + 1), i]);
  (odd.get(key) ?? odd.set(key, []).get(key)!).push({ c, list, ts, i });
}
for (const group of odd.values()) {
  group.sort((a, b) => ALL(a.c, b.c));
  let more = 0;
  group.forEach((x, n) => {
    if (n === 0 || ALL(group[n - 1].c, x.c) !== 0) more++;
    if (more < STEP) elements.set(x.c, x.list.map((e, k) => [e.p, e.s, k === x.i ? x.ts[k] + more : k > x.i ? 1 : x.ts[k]]));
  });
}
// An accented letter whose own letter has a weight of its own: ǽ is æ and an accent.
for (const c of [...rest, ...marks]) {
  if (elements.has(c)) continue;
  const own = [...c.normalize("NFD")].map((x) => elements.get(x));
  if (own.length > 1 && own.every(Boolean)) elements.set(c, own.flat() as Element[]);
}
for (const c of ignored) elements.set(c, []);

// ---- the same as channel_order.rs, on the table ----
const HAN_FROM = singles.length + 2;
// In canonical order, a mark (combining class above 0) can change places with the one beside it.
const moves = (c: string) => (c + "\u0334").normalize("NFD") !== c.normalize("NFD") + "\u0334" || ("\u0301" + c).normalize("NFD") !== "\u0301" + c.normalize("NFD");
const isMark = new Set([...marks, ...[...rest, ...ignored].filter((c) => /^\p{M}$/u.test(c) && moves(c))]);
const first = new Set<string>(), second = new Set<string>();
function elementsOf(c: string): Element[] | null {
  const code = c.codePointAt(0)!;
  if (code >= HAN[0] && code <= HAN[1]) return [[HAN_FROM + hanPlace.get(code)!, 1, 1]];
  if (code >= 0xac00 && code <= 0xd7a3) return [...c.normalize("NFD")].flatMap((x) => elements.get(x)!);
  return elements.get(c) ?? null;
}
function keyOf(text: string): number[] | null {
  const levels: number[][] = [[], [], []];
  let before = "";
  for (const c of text) {
    const list = elementsOf(c);
    if (!list || (isMark.has(c) && isMark.has(before)) || (first.has(before) && second.has(c))) return null;
    for (const e of list) e.forEach((w, i) => { if (w) levels[i].push(w); });
    before = c;
  }
  return [...levels[0], 0, ...levels[1], 0, ...levels[2]];
}
const compareKeys = (a: number[], b: number[]) => {
  for (let i = 0; i < Math.min(a.length, b.length); i++) if (a[i] !== b[i]) return a[i] < b[i] ? -1 : 1;
  return Math.sign(a.length - b.length);
};

// ---- characters that are more, or less, side by side than apart ----
const known = [...elements.keys()];
for (const a of known) {
  if (isMark.has(a)) continue;
  // A NUL between two counts for nothing, but keeps them apart.
  const apart = a + "\0";
  for (const b of known) if (ALL(a + b, apart + b) !== 0) { first.add(a); second.add(b); }
}

// ---- the check: random texts, most of them alike ----
let seed = 7;
const random = (n: number) => { seed = (Math.imul(seed, 1103515245) + 12345) >>> 0; return (seed >>> 8) % n; };
const alike = new Map<number, string[]>();
for (const [c, list] of elements) for (const e of list) (alike.get(e[0]) ?? alike.set(e[0], []).get(e[0])!).push(c);
const pick = (list: string[]) => list[random(list.length)];
const some = (): string => {
  const n = random(40);
  if (n < 2) return String.fromCodePoint(HAN[0] + random(HAN[1] - HAN[0] + 1));
  if (n < 4) return String.fromCodePoint(0xac00 + random(11172));
  if (n < 14) return String.fromCodePoint(32 + random(95));
  if (n < 17) return pick(ignored);
  return pick(known);
};
/** A text that differs from this one in form, an accent or little else. */
function near(text: string): string {
  const out = [...text].map((c) => {
    const list = elementsOf(c);
    if (!list?.length || random(3) === 0) return c;
    if (list.length > 1 && random(2)) return list.map((e) => (e[0] ? pick(alike.get(e[0])!) : random(2) ? pick(accents[Math.max(0, Math.min(accents.length - 1, Math.floor(e[1] / STEP) - 2))]) : "")).join("");
    return pick(alike.get(list[0][0]) ?? [c]);
  });
  if (random(4) === 0) out.splice(random(out.length + 1), 0, random(2) ? pick(marks) : pick(ignored));
  return out.join("");
}
const wrong = new Map<string, number>();
let checked = 0;
for (let i = 0; i < 1_000_000; i++) {
  const a = Array.from({ length: 1 + random(4) }, some).join(""), b = random(8) ? near(a) : some() + some();
  const ka = keyOf(a), kb = keyOf(b);
  if (!ka || !kb) continue;
  checked++;
  if (compareKeys(ka, kb) !== Math.sign(ALL(a, b))) {
    if (wrong.size < 20) console.error(JSON.stringify([a, b]), [...a].map((c) => c.codePointAt(0)!.toString(16)).join(" "), "|", [...b].map((c) => c.codePointAt(0)!.toString(16)).join(" "), ALL(a, b));
    for (const c of new Set([...a, ...b])) wrong.set(c, (wrong.get(c) ?? 0) + 1);
  }
}
if (wrong.size) {
  console.error([...wrong].sort((a, b) => b[1] - a[1]).slice(0, 20));
  throw new Error("the table does not give Node's order");
}

// ---- written ----
const n36 = (n: number) => n.toString(36);
let previous = 0;
const lines = [...elements].sort((a, b) => a[0].codePointAt(0)! - b[0].codePointAt(0)!).map(([c, list]) => {
  const code = c.codePointAt(0)!, distance = code - previous;
  previous = code;
  const flags = `${first.has(c) ? "<" : ""}${second.has(c) ? ">" : ""}${isMark.has(c) ? "!" : ""}`;
  return `${flags}${n36(distance)} ${list.map(([p, s, t]) => (t !== 1 ? `${n36(p)}.${n36(s)}.${n36(t)}` : s !== 1 ? `${n36(p)}.${n36(s)}` : n36(p))).join(",")}`.trimEnd();
});
const runs: string[] = [];
for (let i = 0, end = HAN[0]; i < han.length;) {
  let n = 1;
  while (han[i + n] === han[i] + n) n++;
  runs.push(n36(han[i] - end) + (n > 1 ? "." + n36(n) : ""));
  end = han[i] + n;
  i += n;
}
fs.writeFileSync(path.join(here, "../../crates/base/src/channel_order.txt"), `${n36(HAN_FROM)}\n${runs.join(" ")}\n${lines.join("\n")}\n`);

// Names in Node's order, each with whether it equals the one before; and texts that are left to Node.
const names = new Set([
  "", "BBC One", "BBC ONE", "bbc one", "BBC One HD", "BBC One +1", "BBC-One", "BBC_One", "BBC: One", "BBCOne", "Télé 5", "Tele 5", "TELE 5", "Télé 5\u0301", "ÉTV", "ETV", "etv", "Étv",
  "UK | Sky", "UK| Sky", "UK: Sky", "UK ▎ Sky", "◉ LIVE", "●LIVE", "★ News", "News ᴴᴰ", "News HD", "News hd", "News ⁴ᴷ", "News 4K", "News Ⓗ", "ＮＥＷＳ", "News", "NEWS", "𝗡𝗲𝘄𝘀", "œuvre", "oeuvre", "Œuvre",
  "Æther", "Aether", "ß", "ss", "SS", "ẞ", "Ñandú", "Nandu", "Ö1", "O1", "OE1", "Россия 1", "россия 1", "Рoссия", "Йота", "Иота", "ΕΡΤ1", "ερτ1", "الجزيرة", "الجزيره", "العربية", "ערוץ 12", "आज तक", "ஜெயா", "東京", "中央", "중앙", "KBS", "テレ朝", "てれ朝", "テレビ",
  "don't", "don’t", "don‘t", "dont", "“Q”", "\"Q\"", "1½", "1 1/2", "№1", "No1", "a\tb", "a b", "a\u00a0b", "a\u00adb", "ab", "Ã©tv", "🇬🇧 UK", "🇺🇸 US", "📺 TV", "⚽ Sport", "🅷🅳", "A&E", "A.E", "A/E", "E!", "24/7", "#1", "100", "20", "3", "٣",
]);
while (names.size < 2600) {
  const a = Array.from({ length: 1 + random(5) }, some).join("");
  if (!keyOf(a)) continue;
  names.add(a);
  const b = near(a);
  if (keyOf(b)) names.add(b);
}
const left = [...names].filter((x) => !keyOf(x));
const ordered = [...names].filter((x) => keyOf(x)).sort((a, b) => ALL(a, b) || (a < b ? -1 : 1));
const sorted = ordered.map((x, i) => [x, i > 0 && ALL(ordered[i - 1], x) === 0 ? 1 : 0]);
for (const x of ["\u0e40\u0e01", "e\u0323\u0301", "l\u00b7l", "\u{20000}"]) if (!left.includes(x)) { if (keyOf(x)) throw new Error(`described: ${x}`); left.push(x); }
fs.writeFileSync(path.join(here, "channel-order.json"), `{"icu":${JSON.stringify(process.versions.icu)},"left":${JSON.stringify(left)},"sorted":[\n${sorted.map((x) => JSON.stringify(x)).join(",\n")}\n]}\n`);
console.log({ characters: elements.size, leftOut: rest.length + marks.length + ignored.length - elements.size, first: first.size, second: second.size, checked, names: sorted.length, left });
