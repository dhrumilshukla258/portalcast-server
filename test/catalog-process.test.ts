// The snapshot built in a child process (setting catalogBuild = process): the same file as the
// worker's, nothing left behind when the child is killed, and the worker after two failures.
import { test } from "node:test";
import assert from "node:assert/strict";
import fs from "fs";
import os from "os";
import path from "path";
import { buildSnapshot } from "../src/content/catalog/builder";
import { buildSnapshotInProcess, stopProcessBuild } from "../src/content/catalog/buildProcess";
import { writeSnapshotFile } from "../src/content/catalog/format";
import { initDB } from "../src/db";
import { loadSettings, saveSetting } from "../src/config/settings";
import { ContentMeta } from "../src/models/ContentMeta";
import { startCatalogSnapshot, rebuildCatalogSnapshot, catalogSnapshot, setChildBuildForTest } from "../src/content/catalog/store";
import { COLUMNS, makeDb } from "./fixtures/catalogDb";

const input = (dbPath: string) => ({ dbPath, copyColumns: COLUMNS, genres: { movie: ["10", "11"], series: ["20"] }, chunkBits: 7 });
const tmpDir = () => fs.mkdtempSync(path.join(os.tmpdir(), "pc-catalog-proc-"));

test("the child writes the same file as the worker build, byte for byte, under the same name", async () => {
  const dbFile = await makeDb();
  const out = await buildSnapshot(input(dbFile));
  const dirA = tmpDir(), dirB = tmpDir();
  const a = await writeSnapshotFile(dirA, { version: out.version, builtAt: "2026-01-01T00:00:00.000Z", checksum: out.checksum, counts: out.counts }, out.sections);
  const child = await buildSnapshotInProcess(input(dbFile), dirB, { builtAt: "2026-01-01T00:00:00.000Z" });
  assert.equal(path.basename(child.file), path.basename(a));
  assert.equal(child.checksum, out.checksum);
  assert.ok(fs.readFileSync(a).equals(fs.readFileSync(child.file)), "same bytes");
  assert.deepEqual(fs.readdirSync(dirB), [path.basename(a)], "no temporary file left");
});

test("a child killed once its temporary file exists leaves no file; only old leftovers are cleaned", async () => {
  const dbFile = await makeDb();
  const dir = tmpDir();
  const hour = new Date(Date.now() - 3_600_000);
  fs.writeFileSync(path.join(dir, "snapshot-build-0-0.tmp"), "old");
  fs.utimesSync(path.join(dir, "snapshot-build-0-0.tmp"), hour, hour);
  fs.writeFileSync(path.join(dir, "snapshot-build-1-1.tmp"), "maybe another build's");
  const build = buildSnapshotInProcess(input(dbFile), dir, { holdBeforeRenameMs: 30_000 });
  const failed = assert.rejects(build, /killed/);
  const seen = () => fs.readdirSync(dir).filter((n) => /^snapshot-build-\d+-\d{10,}\.tmp$/.test(n)).length;
  for (let i = 0; i < 1000 && seen() === 0; i++) await new Promise((r) => setTimeout(r, 10));
  assert.equal(seen(), 1, "the child wrote its temporary file");
  stopProcessBuild();
  await failed;
  assert.deepEqual(fs.readdirSync(dir), ["snapshot-build-1-1.tmp"], "its own file and the old one are gone; a recent foreign one stays");
});

test("a failed child keeps the old snapshot; two failures in a row switch to the worker", async () => {
  await initDB();
  await loadSettings();
  await saveSetting("catalogSnapshot", true);
  await saveSetting("catalogBuild", "process");
  await ContentMeta.upsert({ id: "movie_1", type: "movie", name: "One", portalCategoryId: "1", groupKey: "movie:one", enrichedAt: new Date() } as any);
  await startCatalogSnapshot(); // first build: a real child
  const first = catalogSnapshot();
  assert.ok(first, "built by the child at start");

  let calls = 0;
  setChildBuildForTest(async () => { calls++; throw new Error("child exited 1: boom"); });
  await rebuildCatalogSnapshot("t1");
  assert.equal(catalogSnapshot(), first, "kept after the first failure");
  await rebuildCatalogSnapshot("t2");
  assert.equal(catalogSnapshot(), first, "kept after the second failure");
  assert.equal(calls, 2);
  await ContentMeta.upsert({ id: "movie_2", type: "movie", name: "Two", portalCategoryId: "1", groupKey: "movie:two", enrichedAt: new Date() } as any);
  await rebuildCatalogSnapshot("t3");
  assert.equal(calls, 2, "the child is not tried again");
  const third = catalogSnapshot();
  assert.ok(third && third !== first && third.version > first.version, "the worker built it");
});
