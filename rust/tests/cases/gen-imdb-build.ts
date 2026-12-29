// Writes rust/tests/cases/imdb-build.json: six small IMDb files (invented titles and people only) per case, and
// the tables of the imdb.db that Node's own build makes from them (src/content/imdbIndex.ts buildImdbIndex, run for
// real on files in a temp folder, no network). rust/crates/titles/src/imdb_build.rs must build the same rows (titles, names, credits,
// meta counts); a case Node's build fails on (`node: null`) must fail there too.
//   files: each is text (gzipped here), {bytes: [...]} (bytes, gzipped), {members: [...]} (gzip members one after
//   the other) or {raw: [...]} (the gzip file's own bytes). cut: {file, drop}: that many bytes are cut off its end.
// Run: node scripts/in-temp.mjs rust/tests/cases/gen-imdb-build.ts
import fs from "fs";
import os from "os";
import path from "path";
import zlib from "zlib";

const temp = fs.mkdtempSync(path.join(os.tmpdir(), "pc-gen-imdb-build-"));
process.env.SQLITE_DB_PATH = temp;
process.env.JWT_SECRET = "test-secret-for-the-imdb-build-cases-only-9876543210";
const here = path.dirname(new URL(import.meta.url).pathname.replace(/^\/([A-Za-z]:)/, "$1"));
const thisYear = new Date().getFullYear();

let seed = 0x696d6462;
const rand = () => {
  seed |= 0; seed = (seed + 0x6d2b79f5) | 0;
  let t = Math.imul(seed ^ (seed >>> 15), 1 | seed);
  t = (t + Math.imul(t ^ (t >>> 7), 61 | t)) ^ t;
  return ((t ^ (t >>> 14)) >>> 0) / 4294967296;
};
const int = (n: number) => Math.floor(rand() * n);
const pick = <T>(xs: T[]): T => xs[int(xs.length)];
const chance = (p: number) => rand() < p;

type Spec = string | { bytes: number[] } | { members: Spec[] } | { raw: number[] };
type Names = "ratings" | "basics" | "akas" | "crew" | "principals" | "names";
interface Case { name: string; files: Record<Names, Spec>; cut?: { file: Names; drop: number } }

const H: Record<Names, string> = {
  ratings: "tconst\taverageRating\tnumVotes",
  basics: "tconst\ttitleType\tprimaryTitle\toriginalTitle\tisAdult\tstartYear\tendYear\truntimeMinutes\tgenres",
  akas: "titleId\tordering\ttitle\tregion\tlanguage\ttypes\tattributes\tisOriginalTitle",
  crew: "tconst\tdirectors\twriters",
  principals: "tconst\tordering\tnconst\tcategory\tjob\tcharacters",
  names: "nconst\tprimaryName\tbirthYear\tdeathYear\tprimaryProfession\tknownForTitles",
};
const tsv = (name: Names, rows: (string | number)[][]): string => [H[name], ...rows.map((r) => r.join("\t"))].join("\n") + "\n";
const tt = (n: number) => "tt" + String(n).padStart(7, "0");
const nm = (n: number) => "nm" + String(n).padStart(7, "0");
const N = "\\N";

const gzOf = (s: Spec): Buffer => {
  if (typeof s === "string") return zlib.gzipSync(Buffer.from(s, "utf8"));
  if ("bytes" in s) return zlib.gzipSync(Buffer.from(s.bytes));
  if ("members" in s) return Buffer.concat(s.members.map(gzOf));
  return Buffer.from(s.raw);
};

// ── invented data ────────────────────────────────────────────────────────────────────────────
const A = ["Glass", "Orchard", "Maple", "Harbor", "Lunar", "River", "Night", "Echo", "Silver", "Fox", "Queen", "Garden", "Stone", "Wind", "Tide", "Ember", "Copper", "Willow", "Summit", "Lantern"];
const B = ["Heist", "Road", "House", "Season", "Story", "Code", "Line", "Run", "Gate", "Song"];
const randomTitle = () => (chance(0.25) ? "The " : "") + Array.from({ length: 1 + int(3) }, () => pick(chance(0.7) ? A : B)).join(" ");
const PEOPLE = ["Ana Rivera", "Ben Okafor", "Chloe Park", "Dev Malhotra", "Eli Sorensen", "Fatima Zahra", "Gus Hartley", "Hana Ito", "Ivo Petrov", "Jun Wei", "Kofi Mensah", "Lena Vogel", "Mara Quinn", "Noor Haddad", "Omar Reyes", "Pia Larsen", "Quinn Abbott", "Rosa Delgado", "Sami Aziz", "Tara Nguyen", "Uma Pillai", "Vik Bose", "Zoë Ünïcode", "J. R. O'Neil", "Dr. Éloïse Brandt", "!!!", "日本人"];

/** The invented dataset every hand case starts from: a bit of everything the build has a rule for. */
function basic(): Record<Names, (string | number)[][]> {
  const y = thisYear;
  const basics: (string | number)[][] = [
    [tt(100001), "movie", "The Glass Orchard", "Der Glasgarten", 0, 2001, N, 100, "Drama"],
    [tt(100002), "tvSeries", "Night Code", "Night Code", 0, 2005, 2009, 45, "Crime"],
    [tt(100003), "tvMiniSeries", "River Song", "River Song", 0, 2012, 2012, 45, N],
    [tt(100004), "tvMovie", "Maple Road", "Maple Road", 0, 1998, N, 90, N],
    [tt(100005), "video", "Stone Gate", "Stone Gate", 0, 2003, N, 80, N],
    [tt(100006), "tvSpecial", "Ember Special", "Ember Special", 0, 2010, N, 30, N],
    [tt(100007), "short", "A Short One", "A Short One", 0, 2010, N, 5, N],
    [tt(100008), "tvEpisode", "An Episode", "An Episode", 0, 2010, N, 5, N],
    [tt(100009), "movie", "Adult Title Hidden", "Adult Title Hidden", 1, 2010, N, 90, N],
    [tt(100010), "movie", "Unrated And Old", "Unrated And Old", 0, 1999, N, 90, N],
    [tt(100011), "movie", "Unrated This Year", "Unrated This Year", 0, y, N, 90, N],
    [tt(100012), "movie", "Unrated Last Year", "Unrated Last Year", 0, y - 1, N, 90, N],
    [tt(100013), "movie", "Unrated Two Years Ago", "Unrated Two Years Ago", 0, y - 2, N, 90, N],
    [tt(100014), "movie", "Rated No Year", "Rated No Year", 0, N, N, 90, N],
    [tt(100015), "movie", "Unrated No Year", "Unrated No Year", 0, N, N, 90, N],
    [tt(100016), "movie", "!!!", "???", 0, 2000, N, 90, N],
    [tt(100017), "movie", "The", "The", 0, 2000, N, 90, N],
    [tt(100018), "movie", "Fox & Hound's Café", "Renard et Chien", 0, 2004, N, 90, N],
    [tt(100019), "movie", "The The", "The The", 0, 2004, N, 90, N],
    [tt(49999999), "movie", "Last Number Taken", "Last Number Taken", 0, 2004, N, 90, N],
    [tt(50000000), "movie", "First Number Left Out", "First Number Left Out", 0, 2004, N, 90, N],
    [tt(100022), "movie", "Glass Orchard", "Glass Orchard", 0, 2002, N, 90, N],
    [tt(100023), "movie", "Glass Orchard", "Glass Orchard", 0, 2003, N, 90, N],
    [tt(100024), "tvSeries", "Amélie’s Café — Straße", "İstanbul Nights", 0, 2014, N, 30, N],
    [tt(100025), "movie", "日本 映画", "日本 映画", 0, 2014, N, 30, N],
    [tt(100026), "movie", "Half Rated", "Half Rated", 0, "abcd", "1e3", 30, N],
    [tt(100027), "movie", "Odd Numbers", "Odd Numbers", 0, "2001.5", " 2005 ", 30, N],
  ];
  const ratings: (string | number)[][] = [
    [tt(100001), "7.3", 10388], [tt(100002), "8.05", 227441], [tt(100003), "0.05", 1], [tt(100004), "10.0", 99999999],
    [tt(100005), "6.95", 3], [tt(100006), "5.5", 12], [tt(100007), "5.5", 12], [tt(100008), "5.5", 12], [tt(100009), "5.5", 12],
    [tt(100010), "7.25", 0], [tt(100013), "7.1", 5], [tt(100014), "6.0", 77], [tt(100016), "5.0", 10], [tt(100017), "5.0", 10],
    [tt(100018), "7.77", 400], [tt(100019), "6.65", 31], [tt(49999999), "9.9", 9], [tt(50000000), "9.9", 9], [tt(100022), "8.0", 1000],
    [tt(100024), "7.5", 5000], [tt(100025), "7.5", 5000], [tt(100026), "1e0", "1.5"], [tt(100027), " 6 ", " 77 "], [tt(900000), "3.3", 3],
  ];
  const akas: (string | number)[][] = [
    [tt(100001), 1, "The Glass Orchard", "US", N, N, N, 0],
    [tt(100001), 2, "Glass Orchard", "GB", N, N, N, 0],
    [tt(100001), 3, "Le Verger de Verre", "FR", "fr", N, N, 0],
    [tt(100001), 4, "The Verger", "XX", N, N, N, 0],
    [tt(100001), 5, "???", "XX", N, N, N, 0],
    [tt(100002), 1, "The Night Code Returns", "US", N, N, N, 0],
    [tt(100002), 2, "Nachtcode", "DE", N, N, N, 0],
    [tt(100002), 3, "Night Code", "US", N, N, N, 1],
    [tt(100007), 1, "A Short One Aka", "US", N, N, N, 0],
    [tt(100010), 1, "Unrated And Old Aka", "US", N, N, N, 0],
    [tt(100018), 1, "Fox and Hounds Cafe", "US", N, N, N, 0],
    [tt(100022), 1, "The Glass Orchard", "XX", N, N, N, 0],
    [tt(100024), 1, "Amelie's Cafe", "FR", N, N, N, 0],
    [tt(100024), 2, "ΑΒΓ Ελληνικά", "GR", N, N, N, 0],
    [tt(777777), 1, "Nobody's Title", "US", N, N, N, 0],
  ];
  const crew: (string | number)[][] = [
    [tt(100001), nm(1) + "," + nm(2), nm(3)], [tt(100002), nm(2), N], [tt(100003), N, N], [tt(100004), nm(9), nm(9)],
    [tt(100007), nm(1), N], [tt(100018), nm(4) + "," + nm(4), N], [tt(100022), nm(5) + "," + nm(26), N],
  ];
  const principals: (string | number)[][] = [];
  const cast = (t: number, ids: number[], category = "actor") => ids.forEach((p, i) => principals.push([tt(t), i + 1, nm(p), category, N, N]));
  cast(100001, [2, 3, 4, 5, 6, 7, 8, 9, 10, 11]);
  principals.push([tt(100001), 11, nm(12), "actor", N, N], [tt(100001), 12, nm(13), "actress", N, N]);
  principals.push([tt(100001), N, nm(14), "actor", N, N]);
  principals.push([tt(100001), 2, nm(15), "writer", N, N], [tt(100001), 3, nm(16), "producer", N, N], [tt(100001), 4, nm(1), "director", N, N]);
  cast(100002, [5, 5, 6], "self");
  principals.push([tt(100002), 4, nm(7), "actress", N, N]);
  cast(100003, [27, 25]);
  principals.push([tt(100004), 1, nm(99), "actor", N, N]);
  principals.push([tt(100007), 1, nm(2), "actor", N, N]);
  principals.push([tt(100022), 1, nm(24), "actor", N, N]);
  principals.push([tt(100022), 2, nm(26), "actress", N, N]);
  const names: (string | number)[][] = PEOPLE.map((p, i) => [nm(i + 1), p, 1970 + i, N, "actor", N]);
  names.push([nm(30), "Unneeded Person", N, N, N, N]);
  return { ratings, basics, akas, crew, principals, names };
}

const fromRows = (name: string, d: Record<Names, (string | number)[][]>): Case => ({
  name, files: Object.fromEntries((Object.keys(H) as Names[]).map((k) => [k, tsv(k, d[k])])) as Record<Names, Spec>,
});
const withFile = (c: Case, name: string, file: Names, spec: Spec): Case => ({ ...c, name, files: { ...c.files, [file]: spec } });

function random(): Case {
  const d: Record<Names, (string | number)[][]> = { ratings: [], basics: [], akas: [], crew: [], principals: [], names: [] };
  const ids = Array.from({ length: 260 }, (_, i) => 200000 + i * 3 + int(3));
  for (const n of ids) {
    const type = pick(["movie", "movie", "tvSeries", "tvMovie", "tvMiniSeries", "short", "tvEpisode", "video", "tvSpecial"]);
    const title = randomTitle();
    const year = chance(0.1) ? N : pick([1950, 1999, 2001, 2012, 2019, thisYear, thisYear - 1, thisYear - 3]);
    d.basics.push([tt(n), type, title, chance(0.7) ? title : randomTitle(), chance(0.05) ? 1 : 0, year, chance(0.2) ? 2020 : N, 90, N]);
    if (chance(0.6)) d.ratings.push([tt(n), (1 + rand() * 9).toFixed(1), chance(0.1) ? 0 : 1 + int(900000)]);
    for (let k = 0; k < int(6); k++) d.akas.push([tt(n), k + 1, chance(0.3) ? "The " + randomTitle() : randomTitle(), "XX", N, N, N, 0]);
    if (chance(0.7)) d.crew.push([tt(n), Array.from({ length: 1 + int(3) }, () => nm(1 + int(PEOPLE.length - 2))).join(","), N]);
    for (let k = 0; k < int(14); k++) d.principals.push([tt(n), k + 1, nm(1 + int(PEOPLE.length - 2)), pick(["actor", "actress", "self", "writer", "director", "producer"]), N, N]);
  }
  d.names = PEOPLE.map((p, i) => [nm(i + 1), p, N, N, N, N]);
  return fromRows("random", d);
}

// ── the cases ────────────────────────────────────────────────────────────────────────────────
function cases(): Case[] {
  const out: Case[] = [];
  const base = fromRows("basic", basic());
  out.push(base);
  const shuffle = <T>(xs: T[]): T[] => { const a = [...xs]; for (let i = a.length - 1; i > 0; i--) { const j = int(i + 1); [a[i], a[j]] = [a[j], a[i]]; } return a; };
  const d = basic();
  const unordered = fromRows("not-in-id-order", { ratings: shuffle(d.ratings), basics: shuffle(d.basics), akas: shuffle(d.akas), crew: shuffle(d.crew), principals: shuffle(d.principals), names: shuffle(d.names) });
  out.push(unordered);
  const dup = basic();
  dup.ratings.push([tt(100001), "9.0", 5], [tt(100001), "9.5", 7], [tt(100002), "1.0", 3]);
  out.push(fromRows("repeated-rated-ids", dup));
  const empty = fromRows("headers-only", { ratings: [], basics: [], akas: [], crew: [], principals: [], names: [] });
  out.push(empty);
  const noCredits = basic();
  noCredits.crew = []; noCredits.principals = []; noCredits.names = [];
  out.push(fromRows("no-credits", noCredits));
  // more than ten cast, the same person in both lists, a person that is nowhere in name.basics
  const many = basic();
  for (let k = 1; k <= 25; k++) many.principals.push([tt(100002), k, nm(1 + (k % 20)), pick(["actor", "actress", "self"]), N, N]);
  out.push(fromRows("crowded-cast", many));
  // not a number where a number belongs, short lines, long lines, spaces
  const odd = basic();
  odd.ratings.push(["tt", "5.0", 3], [tt(100011), "x", "y"], ["ttabc", "1.0", 1]);
  odd.basics.push([tt(100030), "movie", "Short Line Only"], [tt(100031), "movie"], [tt(100032)], [tt(100033), "tvSeries", "Tab", "Tab", 0, "", ""], ["xx0100034", "movie", "Bad Prefix", "Bad Prefix", 0, 2001]);
  odd.akas.push([tt(100001)], [tt(100001), 1], [tt(100001), 1, "Two Fields Only"], [tt(100001), 1, "Third Field Last"]);
  // Not here: a person that is not "nm" + digits ("nmx", ""). Node reads it as person 0 (Int32Array) and gives it
  // the name of whoever else is person 0; Rust leaves such a credit out (real files have none; see imdb_build.rs).
  odd.crew.push([tt(100001)], [tt(100002), ""], [tt(100002), "nm0000003,,nm0000003"]);
  odd.principals.push([tt(100001), 1, nm(3)], [tt(100001), 1], [tt(100002), 1, nm(3), "actor"]);
  odd.names.push([nm(31)], ["nm"], ["nmx", "Nobody"], [nm(3), "Chloe Park Again"], [nm(25)]);
  out.push(fromRows("odd-lines", odd));
  // line ends: \r\n, a lone \r, U+2028, blank lines, no last newline
  const text = (n: Names, rows: (string | number)[][]) => tsv(n, rows);
  const b = basic();
  const crlf = fromRows("crlf-and-friends", b);
  crlf.files.basics = text("basics", b.basics).replace(/\n/g, "\r\n");
  crlf.files.akas = text("akas", b.akas).replace(/\n/g, "\r").trimEnd();
  crlf.files.ratings = text("ratings", b.ratings).replace(/\n/g, "\n\n");
  crlf.files.crew = text("crew", b.crew).replace(/\n/g, " ");
  crlf.files.principals = text("principals", b.principals).replace(/\n/g, "\n\r\n").trimEnd();
  out.push(crlf);
  // the same data in gzip members, and with bytes that are not UTF-8 in two titles
  const members = fromRows("gzip-members", basic());
  const halves = (s: string): Spec => { const at = s.indexOf("\n", s.length / 2); return { members: [s.slice(0, at + 1), s.slice(at + 1)] }; };
  for (const k of ["ratings", "basics", "akas", "principals"] as Names[]) members.files[k] = halves(members.files[k] as string);
  out.push(members);
  const bad = fromRows("not-utf8", basic());
  const badLine = (title: number[], id: number) => [...Buffer.from(`${tt(id)}\tmovie\tBad `), ...title, ...Buffer.from(`\tBad\t0\t2002\t\\N\t90\t\\N\n`)];
  bad.files.basics = { bytes: [...Buffer.from(bad.files.basics as string), ...badLine([0xff, 0xfe, 0x41], 100040), ...badLine([0xc3, 0x28, 0xe2, 0x82], 100041)] };
  bad.files.ratings = (bad.files.ratings as string) + `${tt(100040)}\t7.0\t10\n${tt(100041)}\t7.0\t10\n`;
  out.push(bad);
  // files that cannot be read
  const cutAt = (file: Names, drop: number): Case => ({ ...fromRows(`cut-off-${file}`, basic()), cut: { file, drop } });
  for (const f of ["ratings", "basics", "akas", "crew", "principals", "names"] as Names[]) out.push(cutAt(f, 20));
  out.push(withFile(base, "empty-gzip-file", "crew", { raw: [] }));
  out.push(withFile(base, "not-gzip", "names", { raw: [...Buffer.from("not gzip at all")] }));
  out.push(withFile(base, "second-member-cut", "akas", { members: [H.akas + "\n", { raw: [...zlib.gzipSync(Buffer.from("x\n")).subarray(0, 12)] }] }));
  out.push(random());
  return out;
}

// ── running Node's build ─────────────────────────────────────────────────────────────────────
async function main() {
  const imdb = await import("../../../src/content/imdbIndex");
  const { dataDir } = await import("../../../src/infra/paths");
  const sqlite3 = (await import("sqlite3")).default;
  const dbFile = path.join(dataDir, "imdb.db");
  const all = (db: any, sql: string) => new Promise<any[]>((res, rej) => db.all(sql, (e: any, r: any[]) => (e ? rej(e) : res(r))));

  const results: any[] = [];
  let n = 0;
  for (const c of cases()) {
    const dir = path.join(temp, `case-${n++}`);
    fs.mkdirSync(dir);
    const files: Record<string, string> = {};
    for (const k of Object.keys(H) as Names[]) {
      let bytes = gzOf(c.files[k]);
      if (c.cut?.file === k) bytes = bytes.subarray(0, bytes.length - c.cut.drop);
      files[k] = path.join(dir, `${k}.tsv.gz`);
      fs.writeFileSync(files[k], bytes);
    }
    try { fs.unlinkSync(dbFile); } catch { /* none */ }
    let node: any = null, error: string | null = null;
    try {
      await imdb.buildImdbIndex(files as any);
      const db = new sqlite3.Database(dbFile, sqlite3.OPEN_READONLY);
      const names = (await all(db, "SELECT key, id, own FROM names ORDER BY rowid")).map((r) => [r.key, r.id, r.own]);
      const sorted = (await all(db, "SELECT key, id, own FROM names ORDER BY key, id")).map((r) => [r.key, r.id, r.own]);
      if (JSON.stringify(names) !== JSON.stringify(sorted)) throw new Error(`${c.name}: Node's names are not in (key, id) order by rowid`);
      const meta = Object.fromEntries((await all(db, "SELECT k, v FROM meta")).map((r) => [r.k, r.v]));
      node = {
        titles: (await all(db, "SELECT id, kind, year, endYear, votes, rating FROM titles ORDER BY id")).map((r) => [r.id, r.kind, r.year, r.endYear, r.votes, r.rating]),
        names: sorted,
        credits: (await all(db, "SELECT id, hex(d) AS h FROM credits ORDER BY id")).map((r) => [r.id, String(r.h).toLowerCase()]),
        meta: { titles: meta.titles, names: meta.names },
      };
      await new Promise<void>((res) => db.close(() => res()));
    } catch (e: any) {
      if (String(e?.message).includes("not in (key, id) order")) throw e;
      error = String(e?.message ?? e);
    }
    const entry: any = { name: c.name, files: c.files, node };
    if (c.cut) entry.cut = c.cut;
    if (error) entry.error = error;
    results.push(entry);
  }

  // One line per table row, so the file reads and diffs.
  const emit = (v: any, indent: string): string => {
    if (Array.isArray(v) && v.length && v.every((x) => Array.isArray(x))) return "[\n" + v.map((x) => `${indent} ${JSON.stringify(x)}`).join(",\n") + `\n${indent}]`;
    if (v && typeof v === "object" && !Array.isArray(v)) {
      const keys = Object.keys(v);
      return "{\n" + keys.map((k) => `${indent} ${JSON.stringify(k)}: ${emit(v[k], indent + " ")}`).join(",\n") + `\n${indent}}`;
    }
    if (Array.isArray(v) && v.length && v.some((x) => x && typeof x === "object")) return "[\n" + v.map((x) => `${indent} ${emit(x, indent + " ")}`).join(",\n") + `\n${indent}]`;
    return JSON.stringify(v);
  };
  const text = emit({ thisYear, cases: results }, "") + "\n";
  fs.writeFileSync(path.join(here, "imdb-build.json"), text);
  const built = results.filter((r) => r.node).length;
  console.log(`imdb-build.json ${Buffer.byteLength(text)} bytes: ${results.length} cases, ${built} built, ${results.length - built} fail (${results.filter((r) => r.error).map((r) => `${r.name}: ${r.error}`).join("; ")})`);
}
main().then(() => process.exit(0), (e) => { console.error(e); process.exit(1); });
