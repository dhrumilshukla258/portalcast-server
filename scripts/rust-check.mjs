// The checks of the Rust server in one round: layout, lints, tests. kiln stops at the first step that fails, so
// they are one step, and this says at the end what failed. kiln.toml: rust-linux (day to day), rust-linux-all (--all).
//
// - Clippy goes first. Code that does not compile ends the round there: the tests would only repeat its errors.
//   A lint alone does not: the tests still run. Every message is shown once.
// - Day to day only the tests run whose code, or anything it uses, changed since they last passed
//   (rust-areas.mjs). What passed is kept in the target folder, the one place kiln keeps between commits; without
//   it every test runs. With --all every test runs, before a release.
// - What is left out is printed, and a round in which no test ran has failed. So has one with fewer tests than there
//   were, run or left out (test-counts.mjs).
import { spawn } from "node:child_process";
import fs from "node:fs";
import path from "node:path";
import { createInterface } from "node:readline";
import { endToEnd, readAreas } from "./rust-areas.mjs";
import { enoughTests } from "./test-counts.mjs";

process.chdir(path.resolve(import.meta.dirname, ".."));
const all = process.argv.includes("--all");
const PASSED = path.join(process.env.CARGO_TARGET_DIR ?? "target", "passed-rust-tests.json");
const SLOWEST = 25; // tests named with their time at the end
const LANES = 3; // test programs side by side; each has as many threads as there are cores already
const KEPT_PER_AREA = 8; // so going back to an earlier commit does not run its tests again
const results = [];

/** Runs a program and gives each line of its output to `online`; its messages (stderr) go to the log. */
function start(program, args, online, options = {}) {
  return new Promise((done, failed) => {
    const child = spawn(program, args, { stdio: ["ignore", online ? "pipe" : "inherit", "inherit"], ...options });
    child.on("error", failed);
    if (online) createInterface({ input: child.stdout }).on("line", online);
    child.on("close", (code) => done(code === 0));
  });
}

function cargo(args, online) {
  console.log(`$ cargo ${args.join(" ")}`);
  return start("cargo", args, online);
}

/**
 * A test program, started without cargo: it can then say how long each test took. That is still unstable, and
 * RUSTC_BOOTSTRAP allows it to this program alone (cargo would build everything again for it).
 */
function testProgram({ file, folder }, args, online) {
  return start(file, args, online, { cwd: folder, env: { ...process.env, RUSTC_BOOTSTRAP: "1" } });
}

async function step(name, work) {
  const began = Date.now();
  console.log(`\n== ${name}`);
  const { ok, note = "" } = await work();
  results.push(`${ok ? "ok    " : "FAILED"} ${name} (${((Date.now() - began) / 1000).toFixed(1)} s)${note && `: ${note}`}`);
  if (!ok) process.exitCode = 1;
  return ok;
}

const shown = new Set();
/** A cargo command that compiles. Prints each message once, also over several commands; gives the test programs made. */
async function compile(args) {
  const counts = { errors: 0, lints: 0 };
  const programs = [];
  const ok = await cargo([...args, "--message-format=json"], (line) => {
    if (!line.startsWith("{")) return console.log(line);
    const { reason, message, executable, profile, target, manifest_path: manifest } = JSON.parse(line);
    if (reason === "compiler-artifact" && executable && profile.test) programs.push({ file: executable, folder: path.dirname(manifest), whole: target.kind.includes("test"), name: target.name.replace(/^portalcast_/, "") });
    if (reason !== "compiler-message" || !["error", "warning", "error: internal compiler error"].includes(message.level)) return;
    const place = message.spans.find((s) => s.is_primary);
    // "aborting due to 2 previous errors", "3 warnings emitted": what cargo says itself.
    if (!place && !message.code && /^(aborting due to|\d+ warnings? emitted)/.test(message.message)) return;
    const key = place ? `${message.code?.code}|${place.file_name}:${place.line_start}:${place.column_start}` : message.message;
    if (shown.has(key)) return;
    shown.add(key);
    // An error that is not Clippy's own stops the compiler too.
    if (message.level !== "warning" && !message.code?.code.startsWith("clippy::")) counts.errors++;
    else counts.lints++;
    console.log(message.rendered ?? message.message);
  });
  return { ok, ...counts, programs };
}

await step("layout", async () => ({ ok: await cargo(["fmt", "--all", "--check"]) }));

let compiles = false;
await step("lints with the tests", async () => {
  // Without `-D warnings`: a warning must not look like an error of the compiler. It fails the check all the same.
  const { ok, errors, lints } = await compile(["clippy", "--locked", "--workspace", "--tests", "--keep-going"]);
  compiles = errors === 0 && (ok || lints > 0);
  return verdict(ok, errors, lints);
});

// The tests switch on what only they may use (the feature `testing`), and the program must do without: it is checked
// alone, too, while the tests run (they need no compiler any more).
let alone;
const checkAlone = () => step("lints of the program alone", async () => {
  const { ok, errors, lints } = await compile(["clippy", "--locked", "--keep-going"]);
  return verdict(ok, errors, lints);
});

function verdict(ok, errors, lints) {
  const note = [errors && `${errors} compile error${errors > 1 ? "s" : ""}`, lints && `${lints} lint${lints > 1 ? "s" : ""}`].filter(Boolean).join(", ");
  return { ok: ok && errors === 0 && lints === 0, note };
}

if (compiles) await step("tests", tests);
else results.push("LEFT OUT tests: the code does not compile, no test was built or run");
await alone;

console.log(`\n${results.join("\n")}`);

/** What building the tests took: our crates by time, and when each could begin (cargo's own report). */
function sayTimes() {
  try {
    const page = fs.readFileSync(path.join(process.env.CARGO_TARGET_DIR ?? "target", "cargo-timings/cargo-timing.html"), "utf8");
    const units = JSON.parse(page.match(/UNIT_DATA\s*=\s*(\[[\s\S]*?\]);/)[1]);
    const lines = units.filter((u) => u.duration >= 1).sort((a, b) => b.duration - a.duration).slice(0, 12)
      .map((u) => `  ${u.duration.toFixed(1).padStart(6)} s from ${u.start.toFixed(1).padStart(5)} s  ${u.name}${(u.target ?? "").trim() && ` ${u.target.trim()}`}`);
    console.log(`Compiled: ${units.length} units, those of a second and more:\n${lines.join("\n") || "  none"}`);
  } catch (error) {
    console.log(`What was compiled is not known: ${error.message}`);
  }
}

async function tests() {
  const { ok: built, programs } = await compile(["test", "--locked", "--workspace", "--no-run", "--timings"]);
  sayTimes();
  if (!built) return { ok: false, note: "the tests do not compile" };
  alone = checkAlone();

  let areas;
  try {
    areas = readAreas();
  } catch (error) {
    console.log(`Which tests a change needs could not be worked out, so all run: ${error.stack}`);
  }
  let passed = {};
  try {
    passed = JSON.parse(fs.readFileSync(PASSED, "utf8"));
  } catch {
    // no earlier round: everything runs
  }

  // Every test with its program. Each file of the end-to-end tests (rust/tests/front) is an area of its own.
  const known = []; // { name, area, program }
  const counts = {}; // crate → tests that are not `#[ignore]`d
  for (const program of programs) {
    const list = (line) => {
      const name = /^(\S.*): test$/.exec(line)?.[1];
      if (name) known.push({ name, area: program.whole ? endToEnd(name.split("::")[0]) : name.split("::")[0], program });
    };
    let ignored = 0;
    const listed = (await testProgram(program, ["--list", "--format", "terse"], list)) && (await testProgram(program, ["--list", "--ignored", "--format", "terse"], (line) => (ignored += /: test$/.test(line) ? 1 : 0)));
    counts[program.name] = known.filter((t) => t.program === program).length - ignored;
    if (!listed) return { ok: false, note: `the tests of ${program.file} could not be listed` };
  }
  if (known.length === 0) return { ok: false, note: "no test was found" };
  const isEnough = enoughTests("rust", counts);
  const byArea = Map.groupBy(known, (t) => t.area);
  // A test in a place the sources do not explain has no key, so it always runs.
  const keyOf = (area) => {
    const node = area.endsWith(" (end to end)") ? area : `${area} tests`;
    return areas?.nodes.has(node) ? areas.keyOf(node) : undefined;
  };
  const keys = new Map([...byArea.keys()].map((area) => [area, keyOf(area)]));
  const isKnown = (area) => !all && keys.get(area) !== undefined && passed[area]?.includes(keys.get(area));
  const wanted = [...byArea.keys()].filter((area) => !isKnown(area)).sort();
  if (wanted.length === 0) wanted.push([...byArea.keys()].find((area) => area === endToEnd("start")) ?? byArea.keys().next().value); // never a round without a test: the program from outside
  const left = [...byArea.keys()].filter((area) => !wanted.includes(area)).sort();
  const chosen = wanted.flatMap((area) => byArea.get(area) ?? []);
  console.log(`\nTo run: ${chosen.length} of ${known.length} tests, in ${wanted.length} of ${byArea.size} areas${left.length ? `: ${wanted.join(" ")}` : ""}`);
  if (left.length) console.log(`LEFT OUT, passed before with the same code: ${left.join(" ")}\n(every test: kiln platform rust-linux-all)`);

  const seen = new Map(); // program and name → how it ended
  const times = [];
  let ok = true;
  const run = async (program) => {
    const mine = chosen.filter((t) => t.program === program);
    const isAll = mine.length === known.filter((t) => t.program === program).length;
    const name = path.basename(program.file);
    console.log(`begins: ${name}`); // the last that began and did not end is the one that hangs
    const said = [`\n$ ${name}: ${mine.length} tests`]; // printed whole: others run beside it
    const names = new Set(mine.map((t) => t.name));
    const online = (line) => {
      // Not only at the start of a line: a server under test may have written half a line just before.
      const found = /test (\S+)(?: - should panic)? \.\.\. (ok|ignored|FAILED)\b(?:.*<([\d.]+)s>)?/.exec(line);
      const m = found && names.has(found[1]) ? found : null;
      if (m) seen.set(`${program.file} ${m[1]}`, m[2]);
      if (m?.[3]) times.push([Number(m[3]), m[1]]);
      if (m?.[2] !== "ok") said.push(line);
    };
    const args = ["-Z", "unstable-options", "--report-time", ...(isAll ? [] : ["--exact", ...mine.map((t) => t.name)])];
    const passed = await testProgram(program, args, online).catch((error) => (said.push(`could not be started: ${error.message}`), false));
    console.log(said.join("\n"));
    ok = passed && ok;
  };
  const waiting = programs.filter((program) => chosen.some((t) => t.program === program));
  // `base` alone: it has the tests with the shortest limits. Then the end-to-end tests first, the longest.
  const first = waiting.findIndex((program) => program.name === "base");
  if (first >= 0) await run(waiting.splice(first, 1)[0]);
  waiting.sort((one, other) => Number(other.whole) - Number(one.whole) || (counts[other.name] ?? 0) - (counts[one.name] ?? 0));
  const lane = async () => {
    for (let program; (program = waiting.shift()); ) await run(program);
  };
  await Promise.all(Array.from({ length: LANES }, lane));

  const ended = (t) => seen.get(`${t.program.file} ${t.name}`);
  for (const area of wanted) {
    const key = keys.get(area);
    const said = (byArea.get(area) ?? []).map(ended);
    if (key && said.length && said.every((s) => s === "ok" || s === "ignored")) passed[area] = [key, ...(passed[area] ?? []).filter((k) => k !== key)].slice(0, KEPT_PER_AREA);
  }
  fs.mkdirSync(path.dirname(PASSED), { recursive: true });
  fs.writeFileSync(PASSED, JSON.stringify(passed));

  const silent = chosen.filter((t) => !ended(t));
  if (silent.length) {
    ok = false;
    console.log(`Chosen but not run: ${silent.map((t) => t.name).join(" ")}`);
  }
  const slow = times.sort((a, b) => b[0] - a[0]).slice(0, SLOWEST).filter(([s]) => s >= 0.5);
  if (slow.length) console.log(`Slowest: ${slow.map(([s, name]) => `${name} ${s.toFixed(1)} s`).join(", ")}`);
  const count = (how) => chosen.filter((t) => ended(t) === how).length;
  const note = [`${count("ok")} passed`, count("FAILED") && `${count("FAILED")} failed`, count("ignored") && `${count("ignored")} ignored`,
    known.length > chosen.length && `${known.length - chosen.length} left out`].filter(Boolean).join(", ");
  const lost = isEnough ? "" : "; FEWER TESTS THAN KEPT";
  return { ok: ok && isEnough && count("ok") > 0, note: (count("ok") > 0 ? note : `no test passed (${note})`) + lost };
}
