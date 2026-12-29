// `npm test`: runs only the test files whose code changed since they last passed.
// `npm run test:all` runs every file (before a release).
//
// A test file's key is a hash of everything it can load: itself, every source file it imports
// (esbuild's import graph, dynamic imports included), and what all of them share (COMMON). The
// keys that passed are kept in node_modules/.cache, which kiln keeps between jobs. A test that
// finds files by path (__dirname, process.cwd()) reads more than it imports, so it always runs.
import { createHash } from "node:crypto";
import fs from "node:fs";
import path from "node:path";
import { run } from "node:test";
import { spec } from "node:test/reporters";
import { build } from "esbuild";
import { tempFolder } from "./temp-folder.mjs";
import { enoughTests } from "./test-counts.mjs";

const ROOT = path.resolve(import.meta.dirname, "..");
process.chdir(ROOT);
const CACHE = "node_modules/.cache/passed-tests.json";
const KEPT_PER_FILE = 8; // so going back to an earlier commit doesn't run its tests again
const COMMON = ["package.json", "package-lock.json", "tsconfig.json", "scripts/test-changed.mjs", "scripts/temp-folder.mjs"];
const SETUP = "test/setup.ts";
const FINDS_FILES = /\b__dirname\b|\bprocess\.cwd\(|\bimport\.meta\b/;

const all = process.argv.includes("--all");
const files = fs.readdirSync("test").filter((f) => f.endsWith(".test.ts")).sort().map((f) => `test/${f}`);

const { metafile } = await build({
  entryPoints: [...files, SETUP], bundle: true, write: false, metafile: true, outdir: "unused",
  platform: "node", format: "esm", packages: "external", logLevel: "error",
});

const digests = new Map();
function digest(file) {
  if (!digests.has(file)) digests.set(file, createHash("sha256").update(fs.readFileSync(file)).digest("hex"));
  return digests.get(file);
}
function loads(entry) {
  const seen = new Set([entry]);
  for (const f of seen) for (const i of metafile.inputs[f].imports) if (!i.external) seen.add(i.path);
  return seen;
}
const common = [...COMMON, ...loads(SETUP)];
function keyOf(file) {
  const h = createHash("sha256").update(`${process.version} ${process.platform} ${process.arch}\n`);
  for (const f of [...new Set([...common, ...loads(file)])].sort()) h.update(`${f} ${digest(f)}\n`);
  return h.digest("hex");
}

let passed = {};
try {
  passed = JSON.parse(fs.readFileSync(CACHE, "utf8"));
} catch {
  // no earlier run: everything runs
}
const keys = new Map(files.map((f) => [f, keyOf(f)]));
const wanted = files.filter((f) => all || FINDS_FILES.test(fs.readFileSync(f, "utf8")) || !passed[f]?.includes(keys.get(f)));
// Never a round without a test: the one that loads least, when nothing changed.
if (wanted.length === 0 && files.length > 0) wanted.push(files.reduce((a, b) => (loads(b).size < loads(a).size ? b : a)));
const name = (f) => path.basename(f, ".test.ts");
const left = files.filter((f) => !wanted.includes(f));
console.log(`${wanted.length} of ${files.length} test files to run${left.length ? `: ${wanted.map(name).join(" ")}` : ""}`);
if (left.length) console.log(`LEFT OUT, passed before with the same code: ${left.map(name).join(" ")}\n(every file: npm run test:all, kiln platform linux-all)`);
if (files.length === 0) {
  console.error("no test file found");
  process.exit(1);
}

// The tests' own folders go in one, which goes when this process ends.
tempFolder({ inMemory: true });
for (const signal of ["SIGINT", "SIGTERM", "SIGHUP"]) process.on(signal, () => process.exit(1));

const ok = new Set();
const failed = new Set();
const relative = (f) => (f ? path.relative(ROOT, f).split(path.sep).join("/") : "");
const stream = run({
  files: wanted.map((f) => path.resolve(f)),
  concurrency: true,
  execArgv: ["--import", "tsx", "--import", "./test/setup.ts"],
});
stream.on("test:pass", (t) => ok.add(relative(t.file)));
stream.on("test:fail", (t) => failed.add(relative(t.file)));
// Said once for each file, and at the end for all of them.
let counted;
stream.on("test:summary", (summary) => {
  if (summary.file === undefined) counted = summary.counts;
});
stream.on("end", () => {
  if (all) {
    const n = counted && counted.tests - counted.skipped - counted.todo;
    if (n === undefined) console.error("node did not say how many tests ran");
    if (n === undefined || !enoughTests("node", { test: n })) process.exitCode = 1;
  }
  if (ok.size === 0) {
    console.error("no test ran");
    process.exitCode = 1;
  }
  if (failed.size > 0) process.exitCode = 1;
  // A failure that names no file of ours can't be placed: remember nothing from this run.
  if ([...failed].some((f) => !keys.has(f))) return;
  for (const f of wanted) {
    if (!ok.has(f) || failed.has(f)) continue;
    passed[f] = [keys.get(f), ...(passed[f] ?? []).filter((k) => k !== keys.get(f))].slice(0, KEPT_PER_FILE);
  }
  fs.mkdirSync(path.dirname(CACHE), { recursive: true });
  fs.writeFileSync(CACHE, JSON.stringify(passed));
});
stream.compose(new spec()).pipe(process.stdout);
