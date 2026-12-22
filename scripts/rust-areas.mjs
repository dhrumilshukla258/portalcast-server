// Which code each test of the Rust server can reach, read from the sources. rust-check.mjs runs the tests of an
// area (a module of rust/src/main.rs) again when anything they reach has changed.
//
// The code is cut into its items (a function, a type, a constant). An item reaches what it names, what that names,
// and so on; a type reaches every `impl` for it, wherever that stands. What cannot be told apart counts as
// reached: a name nobody declares (a macro makes it) means its whole area, a trait brought in means everybody in the file.
// Comments and the layout do not count.
//
// `node scripts/rust-areas.mjs` prints per area how many areas a change to it tests; with names, which ones.
import { createHash } from "node:crypto";
import fs from "node:fs";
import path from "node:path";

const SRC = "rust/src";
const CASES = "rust/tests/cases";
/** What every test depends on, beside the crate's own attributes in main.rs. */
const COMMON = ["Cargo.toml", "Cargo.lock", "rust-toolchain.toml", "scripts/rust-areas.mjs", "scripts/rust-check.mjs"];
/** The end-to-end tests (rust/tests/front.rs) run the program itself, so they reach all it can do. */
export const WHOLE = "front (end to end)";

const digest = (text) => createHash("sha256").update(text).digest("hex");

/** The text without comments and with nothing between the quotes; and what stood between them, with its place. */
export function lex(text) {
  const out = [];
  const strings = [];
  let length = 0;
  const put = (s) => { out.push(s); length += s.length; };
  const token = /\/\/[^\n]*|\/\*|\b(?:b|c)?r(#*)"|(?:\b[bc])?"|b?'(?:\\(?:u\{[^}]*\}|x..|.)|[^\\'])'/gsu;
  let at = 0;
  for (let m; (m = token.exec(text)); ) {
    put(text.slice(at, m.index));
    let end = token.lastIndex;
    if (m[0].startsWith("//")) {
      // nothing is kept of it
    } else if (m[0] === "/*") {
      const mark = /\/\*|\*\//g;
      mark.lastIndex = end;
      for (let depth = 1; depth > 0; end = mark.lastIndex) {
        const next = mark.exec(text);
        if (!next) throw new Error("a comment does not end");
        depth += next[0] === "/*" ? 1 : -1;
      }
      put(" ");
    } else if (m[0].endsWith('"')) {
      let close = end;
      if (m[1] !== undefined) close = text.indexOf(`"${m[1]}`, end);
      else while (close < text.length && text[close] !== '"') close += text[close] === "\\" ? 2 : 1;
      if (close < 0 || close >= text.length) throw new Error("a string does not end");
      strings.push({ at: length, text: text.slice(end, close) });
      put('""');
      end = close + 1 + (m[1]?.length ?? 0);
    } else {
      strings.push({ at: length, text: m[0] });
      put("' '");
    }
    at = end;
    token.lastIndex = end;
  }
  put(text.slice(at));
  return { code: out.join(""), strings };
}

/** The items of a file or of an inline module, by brackets: [from, to) with attributes, keyword and name. */
function itemsOf(code, from = 0, to = code.length) {
  const items = [];
  let start = from;
  while (start < to) {
    while (start < to && /\s/.test(code[start])) start++;
    if (start >= to) break;
    let at = start;
    let attributes = "";
    for (let m; (m = /^\s*#!?\[/.exec(code.slice(at, at + 200))); ) {
      const end = closing(code, at + m[0].length - 1);
      attributes += code.slice(at, end);
      at = end;
    }
    while (at < to && /\s/.test(code[at])) at++;
    if (at >= to) break; // attributes of the file itself
    const head = /^(?:pub(?:\s*\([^)]*\))?\s+)?(?:default\s+)?(?:(?:async|unsafe|const|extern(?:\s*"")?)\s+)*?(fn|const(?!\s+(?:unsafe\s+|async\s+)?fn\b)|static|use|type|mod|struct|enum|union|trait|impl|macro_rules!|extern\s+crate|\w+!)\s*(?:mut\s+)?(\w+)?/.exec(code.slice(at, at + 300));
    const keyword = head?.[1] ?? "?";
    const toSemicolon = ["const", "static", "use", "type"].includes(keyword);
    let end = at;
    for (; end < to; end++) {
      const c = code[end];
      if (c === "(" || c === "[") end = closing(code, end) - 1;
      else if (c === ";") { end++; break; }
      else if (c === "{") {
        end = closing(code, end);
        if (!toSemicolon) break;
        end--;
      }
    }
    items.push({ from: start, at, to: end, attributes, keyword, name: head?.[2] });
    start = end;
  }
  return items;
}

function closing(code, open) {
  let depth = 0;
  const bracket = /[()[\]{}]/g;
  bracket.lastIndex = open;
  for (let m; (m = bracket.exec(code)); ) {
    if ("([{".includes(m[0])) depth++;
    else if (--depth === 0) return m.index + 1;
  }
  throw new Error("a bracket is not closed");
}

/** What the `use` lines in this code bring in: name → [path, ...]. `*` and `_` keep every path. */
function importsOf(code) {
  const found = new Map();
  const add = (name, steps) => found.set(name, [...(found.get(name) ?? []), steps]);
  const tree = (text, before) => {
    let rest = text.trim();
    const steps = [...before];
    for (;;) {
      if (rest.startsWith("{")) {
        const inside = rest.slice(1, closing(rest, 0) - 1);
        let depth = 0;
        let from = 0;
        for (let i = 0; i <= inside.length; i++) {
          if (i === inside.length || (inside[i] === "," && depth === 0)) {
            if (inside.slice(from, i).trim()) tree(inside.slice(from, i), steps);
            from = i + 1;
          } else if (inside[i] === "{") depth++;
          else if (inside[i] === "}") depth--;
        }
        return;
      }
      const m = /^(\*|\w+)\s*(::)?\s*(?:as\s+(\w+))?/.exec(rest);
      if (!m) return;
      if (m[1] !== "self" || steps.length === 0) steps.push(m[1]);
      if (!m[2]) return add(m[3] ?? steps.at(-1), steps);
      rest = rest.slice(m[0].length);
    }
  };
  for (const m of code.matchAll(/\buse\s+([^;]+);/g)) tree(m[1].replace(/^::/, ""), []);
  return found;
}

const read = (file) => fs.readFileSync(file, "utf8").replaceAll("\r\n", "\n");

function filesUnder(folder) {
  return fs.readdirSync(folder, { withFileTypes: true, recursive: true })
    .filter((e) => e.isFile())
    .map((e) => path.join(e.parentPath, e.name).split(path.sep).join("/"));
}

/** A node is an item ("home::Rows"), an area's tests ("home tests") or what holds for a whole file ("home::*"). */
export function readAreas() {
  const nodes = new Map(); // node → { area, text, strings, uses }
  const node = (id, area) => {
    if (!nodes.has(id)) nodes.set(id, { area, text: "", strings: [], uses: new Set() });
    return nodes.get(id);
  };
  const areas = new Map(); // area → { items: name → node ids, traits, imports, testImports }

  const load = (area, file, isTest) => {
    const scope = areas.get(area);
    const { code, strings } = lex(read(file));
    const put = (id, from, to) => {
      const n = node(id, area);
      n.text += code.slice(from, to);
      for (const s of strings) if (s.at >= from && s.at < to) n.strings.push(s.text);
      return n;
    };
    for (const item of isTest ? [{ from: 0, to: code.length, whole: true }] : itemsOf(code)) {
      const text = code.slice(item.from, item.to);
      if (item.whole || (item.keyword === "mod" && /\bcfg\s*\(\s*(?:all\s*\(\s*)?test\b/.test(item.attributes))) {
        put(`${area} tests`, item.from, item.to);
        for (const [name, paths] of importsOf(text)) scope.testImports.set(name, [...(scope.testImports.get(name) ?? []), ...paths]);
      } else {
        for (const [name, paths] of importsOf(text)) scope.imports.set(name, [...(scope.imports.get(name) ?? []), ...paths]);
        if (item.keyword === "use") continue;
        const named = item.name && !item.keyword.endsWith("!") && item.keyword !== "impl" && item.keyword !== "?" && item.name !== "_";
        const id = named ? `${area}::${item.name}` : item.keyword === "impl" ? `${area}::impl@${item.at}` : `${area}::*`;
        put(id, item.from, item.to);
        if (named) scope.items.set(item.name, id);
        if (item.keyword === "trait") scope.traits.add(id);
        if (item.keyword === "impl") {
          const head = code.slice(item.at, code.indexOf("{", item.at)).replace(/\bwhere\b[\s\S]*/, "");
          const forType = / for\s([\s\S]*)$/.exec(head);
          scope.impls.push({ id, target: forType?.[1] ?? head.replace(/^.*?\bimpl\b/s, ""), trait: forType ? head.slice(0, forType.index) : "" });
        }
      }
      // `mod x;` in here: another file of this area. Its name is a string, so it is read from `strings`.
      for (const m of text.matchAll(/((?:#\[[^\]]*\]\s*)*)(?:pub(?:\([^)]*\))?\s+)?\bmod\s+(\w+)\s*;/g)) {
        const at = item.from + m.index;
        const named = /#\[path\b/.test(m[1]) && strings.find((s) => s.at >= at && s.at < at + m[0].length && s.text.endsWith(".rs"));
        load(area, `${SRC}/${named ? named.text : `${path.basename(file, ".rs")}/${m[2]}.rs`}`, isTest || /\bcfg\s*\(\s*(?:all\s*\(\s*)?test\b/.test(m[1]));
      }
    }
  };

  const main = lex(read(`${SRC}/main.rs`));
  const mainItems = itemsOf(main.code);
  const modules = mainItems.filter((i) => i.keyword === "mod" && main.code[i.to - 1] === ";").map((i) => i.name);
  for (const area of ["main", ...modules]) areas.set(area, { items: new Map(), traits: new Set(), impls: [], imports: new Map(), testImports: new Map() });
  for (const area of modules) load(area, `${SRC}/${area}.rs`, false);
  const mainFn = mainItems.find((i) => i.keyword === "fn" && i.name === "main");
  node("main::main", "main").text = main.code.slice(mainFn.from, mainFn.to);
  areas.get("main").items.set("main", "main::main");
  const end = lex(read("rust/tests/front.rs"));
  Object.assign(node(WHOLE, "main"), { text: end.code, strings: end.strings.map((s) => s.text), uses: new Set(["main::main"]) });

  const whole = (area) => [...areas.get(area).items.values(), ...areas.get(area).impls.map((i) => i.id), `${area}::*`];
  /** The nodes a path from `area` leads to; empty when it is not ours. */
  const resolve = (area, steps, inTests, depth = 0) => {
    const scope = areas.get(area);
    if (depth > 8) return whole(area);
    let [first, ...rest] = steps;
    if (first === "self") return rest.length ? resolve(area, rest, inTests, depth + 1) : [];
    if (first === "crate" || first === "super") {
      while (rest[0] === "super") rest = rest.slice(1);
      if (rest[0] === "*") return first === "super" && inTests ? [] : modules.flatMap(whole);
      if (first === "super" && rest.length && !areas.has(rest[0])) return resolve(area, rest, inTests, depth + 1); // from an inline module
      if (!areas.has(rest[0])) return [];
      if (rest.length === 1) return []; // the module itself: what is taken from it says more
      return inArea(rest[0], rest.slice(1), depth);
    }
    const paths = [...(inTests ? (scope.testImports.get(first) ?? []) : []), ...(scope.imports.get(first) ?? [])];
    if (scope.items.has(first)) return [scope.items.get(first)];
    return paths.filter((p) => p[0] !== first || p.length > 1).flatMap((p) => (["crate", "super", "self"].includes(p[0]) || scope.items.has(p[0]) || scope.imports.has(p[0]) ? resolve(area, [...p, ...rest], inTests, depth + 1) : []));
  };
  const inArea = (area, steps, depth) => {
    const scope = areas.get(area);
    const [first] = steps;
    if (first === "*") return whole(area);
    if (first === "tests" || first === "memory" || first === "measure") return nodes.has(`${area} tests`) ? [`${area} tests`] : whole(area);
    if (scope.items.has(first)) return [scope.items.get(first)];
    if (scope.imports.has(first)) return resolve(area, steps, false, depth + 1);
    return whole(area);
  };

  for (const [id, n] of nodes) {
    if (n.area === "main") {
      if (id === "main::main") for (const m of n.text.matchAll(/\b(\w+)\s*::\s*(\w+)/g)) if (areas.has(m[1])) for (const to of inArea(m[1], [m[2]], 0)) n.uses.add(to);
      continue;
    }
    const inTests = id === `${n.area} tests`;
    const scope = areas.get(n.area);
    // The `use` lines of tests say little: every name they bring in is looked up where it is written.
    const text = n.text.replace(/\buse\s+[^;]+;/g, " ");
    for (const [found] of text.matchAll(/\b[A-Za-z_]\w*(?:\s*::\s*\w+)*/g)) for (const to of resolve(n.area, found.split(/\s*::\s*/), inTests)) n.uses.add(to);
    const always = [scope.imports, ...(inTests ? [scope.testImports] : [])];
    for (const imports of always) {
      for (const p of [...(imports.get("*") ?? []), ...(imports.get("_") ?? [])]) for (const to of resolve(n.area, p, inTests)) n.uses.add(to);
      for (const name of imports.keys()) for (const to of resolve(n.area, [name], inTests)) if (areas.get(nodes.get(to)?.area)?.traits.has(to)) n.uses.add(to);
    }
    if (nodes.has(`${n.area}::*`)) n.uses.add(`${n.area}::*`);
    n.uses.delete(id);
  }
  // A type reaches its `impl`s. One for a type that is not ours hangs on its trait, or on the whole area.
  for (const [area, scope] of areas) {
    for (const { id, target, trait } of scope.impls) {
      const of = (text) => [...text.matchAll(/\b[A-Za-z_]\w*(?:\s*::\s*\w+)*/g)].flatMap(([p]) => resolve(area, p.split(/\s*::\s*/), false));
      let holders = of(target);
      if (holders.length === 0) holders = of(trait);
      if (holders.length === 0) holders = [...scope.items.values()];
      for (const holder of holders) nodes.get(holder)?.uses.add(id);
    }
  }

  // Files that are read, not compiled: each belongs to the nodes with its name (or its folder's) in a string;
  // `title-open-{kind}.json` is all that fit. One that nobody names counts for all that find files by path.
  const words = (n) => n.strings.flatMap((s) => s.split("/")).filter((w) => /^[\w.{}-]+$/.test(w));
  const byWord = new Map();
  const patterns = [];
  for (const [id, n] of nodes) {
    n.files = [];
    for (const w of new Set(words(n))) {
      byWord.set(w, [...(byWord.get(w) ?? []), id]);
      if (/\{\w*\}/.test(w) && w.replace(/\{\w*\}/g, "").length > 5) patterns.push([new RegExp(`^${w.split(/\{\w*\}/).map((x) => x.replaceAll(".", "\\.")).join(".*")}$`), id]);
    }
  }
  const finders = [...nodes].filter(([, n]) => n.strings.includes("CARGO_MANIFEST_DIR")).map(([id]) => id);
  const unclaimed = [];
  const data = [...filesUnder("rust/schema"), ...filesUnder(CASES), ...fs.readdirSync("rust/tests").map((f) => `rust/tests/${f}`).filter((f) => /\.(m?js|json|txt)$/.test(f)),
    ...fs.readdirSync(SRC).filter((f) => !f.endsWith(".rs")).map((f) => `${SRC}/${f}`)].filter((f) => !/\/gen-[^/]*\.ts$/.test(f));
  for (const file of data.sort()) {
    const steps = file.replace(/^rust\/(?:tests\/cases|tests|schema|src)\//, "").split("/");
    const owners = new Set(steps.flatMap((s) => [...(byWord.get(s) ?? []), ...(byWord.get(s.replace(/\.\w+$/, "")) ?? []), ...patterns.filter(([r]) => r.test(s)).map(([, id]) => id)]));
    if (owners.size === 0) unclaimed.push(file);
    for (const id of owners.size ? owners : finders) nodes.get(id).files.push(file);
  }

  const fileDigests = new Map();
  const digestOf = (file) => {
    if (!fileDigests.has(file)) fileDigests.set(file, digest(fs.readFileSync(file)));
    return fileDigests.get(file);
  };
  const rest = mainItems.filter((i) => i !== mainFn && !(i.keyword === "mod" && main.code[i.to - 1] === ";")).map((i) => main.code.slice(i.from, i.to));
  const attributes = main.code.match(/#!\[[^\]]*\]/g) ?? [];
  const common = digest([...attributes, ...rest, ...COMMON.map(digestOf)].join("\n"));
  const own = new Map([...nodes].map(([id, n]) => [id, digest([n.text.replace(/\s+/g, " "), ...n.strings, ...n.files.map((f) => `${f} ${digestOf(f)}`)].join("\n"))]));

  const reach = (id) => {
    const seen = new Set([id]);
    for (const n of seen) for (const next of nodes.get(n)?.uses ?? []) if (nodes.has(next)) seen.add(next);
    return seen;
  };
  // Without the names: a moved item is the same code (`impl`s are named by their place).
  const keyOf = (id) => digest([common, ...[...reach(id)].map((n) => own.get(n)).sort()].join("\n"));
  return { modules, nodes, areas, unclaimed, reach, keyOf };
}

if (process.argv[1] && path.resolve(process.argv[1]) === import.meta.filename) {
  process.chdir(path.resolve(import.meta.dirname, ".."));
  const { modules, nodes, reach, unclaimed } = readAreas();
  const tested = modules.map((m) => `${m} tests`).filter((id) => nodes.has(id));
  const reached = new Map(tested.map((id) => [id, new Set([...reach(id)].map((n) => nodes.get(n).area))]));
  const users = (area) => tested.filter((id) => reached.get(id).has(area)).map((id) => id.slice(0, -" tests".length));
  const asked = process.argv.slice(2);
  for (const area of asked.length ? asked : [...modules].sort((a, b) => users(b).length - users(a).length)) {
    const list = users(area);
    console.log(`${area}: ${list.length} of ${tested.length} areas with tests${asked.length ? `: ${list.join(" ")}` : ""}`);
  }
  if (unclaimed.length) console.log(`files no code names (they count for all that find files by path): ${unclaimed.join(" ")}`);
}
