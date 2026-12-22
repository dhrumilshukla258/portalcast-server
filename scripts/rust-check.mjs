// The checks of the Rust server in one round: layout, lints, tests. kiln stops at the first step that fails, so
// they are one step, and this says at the end what failed. kiln.toml: rust-linux (day to day), rust-linux-all (--all).
//
// - Clippy goes first. Code that does not compile ends the round there: the tests would only repeat its errors.
//   A lint alone does not: the tests still run. Every message is shown once.
// - Day to day only the tests run whose code, or anything it uses, changed since they last passed
//   (rust-areas.mjs). What passed is kept in the target folder, the one place kiln keeps between commits; without
//   it every test runs. With --all every test runs, before a release.
// - What is left out is printed, and a round in which no test ran has failed.
import { spawn } from "node:child_process";
import fs from "node:fs";
import path from "node:path";
import { createInterface } from "node:readline";
import { readAreas, WHOLE } from "./rust-areas.mjs";

process.chdir(path.resolve(import.meta.dirname, ".."));
const all = process.argv.includes("--all");
const PASSED = path.join(process.env.CARGO_TARGET_DIR ?? "target", "passed-rust-tests.json");
const KEPT_PER_AREA = 8; // so going back to an earlier commit does not run its tests again
const results = [];

/** Runs cargo and gives each line of its output to `online`; its messages (stderr) go to the log. */
function cargo(args, online) {
  console.log(`$ cargo ${args.length > 12 ? `${args.slice(0, 8).join(" ")} … (${args.length - 8} names)` : args.join(" ")}`);
  return new Promise((done, failed) => {
    const child = spawn("cargo", args, { stdio: ["ignore", online ? "pipe" : "inherit", "inherit"] });
    child.on("error", failed);
    if (online) createInterface({ input: child.stdout }).on("line", online);
    child.on("close", (code) => done(code === 0));
  });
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
/** A cargo command that compiles. Prints each message once, also over several commands. */
async function compile(args) {
  const counts = { errors: 0, lints: 0 };
  const ok = await cargo([...args, "--message-format=json"], (line) => {
    if (!line.startsWith("{")) return console.log(line);
    const { reason, message } = JSON.parse(line);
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
  return { ok, ...counts };
}

await step("layout", async () => ({ ok: await cargo(["fmt", "--check"]) }));

let compiles = false;
await step("lints", async () => {
  // Without `-D warnings`: a warning must not look like an error of the compiler. It fails the check all the same.
  const { ok, errors, lints } = await compile(["clippy", "--locked", "--all-targets", "--keep-going"]);
  compiles = errors === 0 && (ok || lints > 0);
  const note = [errors && `${errors} compile error${errors > 1 ? "s" : ""}`, lints && `${lints} lint${lints > 1 ? "s" : ""}`].filter(Boolean).join(", ");
  return { ok: ok && errors === 0 && lints === 0, note };
});

if (compiles) await step("tests", tests);
else results.push("LEFT OUT tests: the code does not compile, no test was built or run");

console.log(`\n${results.join("\n")}`);

async function tests() {
  if (!(await compile(["test", "--locked", "--no-run"])).ok) return { ok: false, note: "the tests do not compile" };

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

  const names = [];
  const list = (line) => {
    const name = /^(\S.*): test$/.exec(line)?.[1];
    if (name) names.push(name);
  };
  if (!(await cargo(["test", "--locked", "--bin", "portalcast", "--", "--list", "--format", "terse"], list)) || names.length === 0) return { ok: false, note: "the tests could not be listed" };
  const byArea = Map.groupBy(names, (name) => name.split("::")[0]);
  // A test in a place the sources do not explain has no key, so it always runs.
  const keyOf = (area) => (areas?.nodes.has(area === WHOLE ? WHOLE : `${area} tests`) ? areas.keyOf(area === WHOLE ? WHOLE : `${area} tests`) : undefined);
  const keys = new Map([...byArea.keys(), WHOLE].map((area) => [area, keyOf(area)]));
  const isKnown = (area) => !all && keys.get(area) !== undefined && passed[area]?.includes(keys.get(area));
  const wanted = [...byArea.keys()].filter((area) => !isKnown(area)).sort();
  const left = [...byArea.keys()].filter(isKnown).sort();
  const chosen = wanted.flatMap((area) => byArea.get(area));
  // The program from outside: after any change to what it does, and when nothing else is to run.
  const runsWhole = !isKnown(WHOLE) || chosen.length === 0;
  console.log(`\nTo run: ${chosen.length} of ${names.length} tests, in ${wanted.length} of ${byArea.size} areas${left.length && wanted.length ? `: ${wanted.join(" ")}` : ""}${runsWhole ? `; ${WHOLE}` : ""}`);
  if (left.length || !runsWhole) console.log(`LEFT OUT, passed before with the same code: ${[...left, ...(runsWhole ? [] : [WHOLE])].join(" ")}\n(every test: kiln platform rust-linux-all)`);

  const count = { ok: 0, ignored: 0, FAILED: 0 };
  const seen = new Map();
  const online = (line) => {
    const m = /^test (.+?)(?: - should panic)? \.\.\. (ok|ignored|FAILED)\b/.exec(line);
    if (m) {
      seen.set(m[1], m[2]);
      count[m[2]]++;
    }
    if (m?.[2] !== "ok") console.log(line);
  };
  const remember = (area) => {
    const key = keys.get(area);
    if (key) passed[area] = [key, ...(passed[area] ?? []).filter((k) => k !== key)].slice(0, KEPT_PER_AREA);
  };
  let ok = true;
  if (chosen.length) {
    const only = left.length ? ["--exact", ...chosen] : [];
    ok = await cargo(["test", "--locked", "--no-fail-fast", "--bin", "portalcast", "--", ...only], online);
    for (const area of wanted) {
      const said = byArea.get(area).map((name) => seen.get(name));
      if (said.every((s) => s === "ok" || s === "ignored")) remember(area);
    }
    const silent = chosen.filter((name) => !seen.has(name));
    if (silent.length) {
      ok = false;
      console.log(`Chosen but not run: ${silent.join(" ")}`);
    }
  }
  if (runsWhole) {
    const before = count.ok;
    const good = await cargo(["test", "--locked", "--no-fail-fast", "--test", "front"], online);
    if (good && count.ok > before) remember(WHOLE);
    else ok = false;
  }
  fs.mkdirSync(path.dirname(PASSED), { recursive: true });
  fs.writeFileSync(PASSED, JSON.stringify(passed));
  const leftTests = names.length - chosen.length;
  const note = [`${count.ok} passed`, count.FAILED && `${count.FAILED} failed`, count.ignored && `${count.ignored} ignored`, leftTests && `${leftTests} left out`, !runsWhole && `${WHOLE} left out`].filter(Boolean).join(", ");
  return { ok: ok && count.ok > 0, note: count.ok > 0 ? note : `no test passed (${note})` };
}
