// Setting catalogBuild = rust (src/content/catalog/buildProcess.ts, store.ts): what the Rust program is
// given and how its answer is read, with a stand-in for it, and Node building when there is no program
// or it fails. The program itself is tested in rust/crates/titles/src/catalog_build.rs.
import { test } from "node:test";
import assert from "node:assert/strict";
import fs from "fs";
import os from "os";
import path from "path";
import { buildSnapshot } from "../src/content/catalog/builder";
import { buildSnapshotInProcess, rustBuildProgram, setRustBuildProgramForTest, stopProcessBuild } from "../src/content/catalog/buildProcess";
import { writeSnapshotFile } from "../src/content/catalog/format";
import { startCatalogSnapshot, rebuildCatalogSnapshot, catalogSnapshot, catalogStatus } from "../src/content/catalog/store";
import { initDB } from "../src/db";
import { loadSettings, saveSetting } from "../src/config/settings";
import { ContentMeta } from "../src/models/ContentMeta";
import { COLUMNS, makeDb } from "./fixtures/catalogDb";

const dir = fs.mkdtempSync(path.join(os.tmpdir(), "pc-catalog-rust-"));
/** The stand-in: `node script <mode> <file> <notes>`. It notes what it was given and each start. */
const script = path.join(dir, "program.js");
fs.writeFileSync(script, `
const fs = require("fs"), path = require("path");
const [mode, file, notes] = process.argv.slice(2);
const say = (o) => process.stdout.write(JSON.stringify(o) + "\\n");
let line = "", ended = false;
process.stdin.on("end", () => { ended = true; });
process.stdin.on("data", (d) => {
  line += d;
  if (!line.endsWith("\\n")) return;
  const given = JSON.parse(line);
  fs.appendFileSync(notes, JSON.stringify({ given, env: Object.keys(process.env) }) + "\\n");
  say({ stage: "measure", ms: 1 });
  if (mode === "fail") { say({ error: "a date only Node reads" }); process.exitCode = 1; process.stdin.destroy(); return; }
  fs.mkdirSync(given.dir, { recursive: true });
  const tmp = path.join(given.dir, given.tmpName);
  fs.copyFileSync(file, tmp);
  if (mode === "hang") return;
  setTimeout(() => {
    if (ended) { say({ error: "stdin was closed" }); process.exit(1); }
    const to = path.join(given.dir, path.basename(file));
    fs.renameSync(tmp, to);
    const text = fs.readFileSync(to), header = JSON.parse(text.subarray(12, 12 + text.readUInt32LE(8)).toString());
    say({ stage: "finish", ms: 1 });
    say({ version: header.version, builtAt: header.builtAt, file: to, counts: header.counts, stages: {}, readMs: 1, heapMb: 9, checksum: mode === "lie" ? "0" : header.checksum });
    process.exit(0);
  }, 100);
});
`);
let n = 0;
const standIn = (mode: string, file = "") => {
  const notes = path.join(dir, `notes-${++n}.txt`);
  setRustBuildProgramForTest([process.execPath, script, mode, file, notes]);
  return () => (fs.existsSync(notes) ? fs.readFileSync(notes, "utf8").trim().split("\n").map((l) => JSON.parse(l)) : []);
};
const made = async () => {
  const input = { dbPath: await makeDb(), copyColumns: COLUMNS, genres: { movie: ["10", "11"], series: ["20"] }, chunkBits: 7 };
  const out = await buildSnapshot(input);
  const file = await writeSnapshotFile(path.join(dir, `made-${++n}`), { version: out.version, builtAt: "2026-01-01T00:00:00.000Z", checksum: out.checksum, counts: out.counts }, out.sections);
  return { input, file, checksum: out.checksum };
};

test("the program is known only from the Rust server, by its whole path", () => {
  const look = (value: string | undefined) => {
    if (value === undefined) delete process.env.PORTALCAST_FRONT_PROGRAM; else process.env.PORTALCAST_FRONT_PROGRAM = value;
    setRustBuildProgramForTest(undefined);
    return rustBuildProgram();
  };
  assert.equal(look(undefined), null);
  assert.equal(look("portalcast"), null);
  assert.equal(look(path.join(dir, "not-there")), null);
  assert.deepEqual(look(process.execPath), [process.execPath, "catalog-build"]);
  look(undefined);
});

test("the program gets the input as one line, no secrets and an open stdin; its last line is the answer", async () => {
  const { input, file, checksum } = await made();
  const notes = standIn("build", file);
  const out = await buildSnapshotInProcess(input, path.join(dir, "out"), { rust: true, builtAt: "2026-01-01T00:00:00.000Z" });
  assert.equal(out.checksum, checksum);
  assert.equal(out.heapMb, 9);
  assert.ok(fs.readFileSync(out.file).equals(fs.readFileSync(file)));
  const [{ given, env }] = notes();
  assert.deepEqual(given.input, input);
  assert.equal(given.dir, path.join(dir, "out"));
  assert.match(given.tmpName, /^snapshot-build-\d+-\d+\.tmp$/);
  assert.equal(given.builtAt, "2026-01-01T00:00:00.000Z");
  const known = new Set(["PATH", "SYSTEMROOT", "WINDIR", "TMPDIR", "TMP", "TEMP", "NODE_OPTIONS"]);
  if (process.platform === "linux") assert.deepEqual(env.filter((k: string) => !known.has(k.toUpperCase())), []);
  assert.ok(!env.includes("SQLITE_DB_PATH"));
});

test("a program stopped half way leaves no file and says how far it came", async () => {
  const { input, file } = await made();
  const notes = standIn("hang", file);
  const to = path.join(dir, "stopped");
  const failed = assert.rejects(buildSnapshotInProcess(input, to, { rust: true }), /killed.*after stage measure/);
  const there = () => fs.existsSync(to) && fs.readdirSync(to).length > 0;
  for (let i = 0; i < 1000 && !there(); i++) await new Promise((r) => setTimeout(r, 10));
  assert.ok(there());
  stopProcessBuild();
  await failed;
  assert.equal(notes().length, 1);
  assert.deepEqual(fs.readdirSync(to), []);
});

test("Node builds where there is no program and, in the same turn, when it fails; after two failures it is not asked", async () => {
  await initDB();
  await loadSettings();
  await saveSetting("catalogSnapshot", true);
  await saveSetting("catalogBuild", "rust");
  await ContentMeta.upsert({ id: "movie_1", type: "movie", name: "One", portalCategoryId: "1", groupKey: "movie:one", enrichedAt: new Date() } as any);
  setRustBuildProgramForTest(null);
  await startCatalogSnapshot();
  assert.ok(catalogSnapshot());
  assert.equal(catalogStatus().build, "process");

  const failing = standIn("fail");
  await rebuildCatalogSnapshot("t1");
  assert.equal(failing().length, 1);
  assert.equal(catalogStatus().reason, "t1");
  assert.equal(catalogStatus().build, "process");

  // One that works clears the count.
  const working = standIn("build", (await made()).file);
  await rebuildCatalogSnapshot("t2");
  assert.equal(working().length, 1);
  assert.equal(catalogStatus().build, "rust");
  assert.equal(catalogSnapshot()!.builtAt, "2026-01-01T00:00:00.000Z");

  const lying = standIn("lie", (await made()).file);
  await rebuildCatalogSnapshot("t3");
  await rebuildCatalogSnapshot("t4");
  await rebuildCatalogSnapshot("t5");
  assert.equal(lying().length, 2, "not asked a third time");
  assert.equal(catalogStatus().reason, "t5");
  assert.equal(catalogStatus().build, "process");
  assert.ok(catalogSnapshot()!.copyIndex("movie_1") >= 0, "Node's own build is in use");
});
