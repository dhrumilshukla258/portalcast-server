// Setting catalogHold = onDemand: Node keeps the version and header of the snapshot file, loads the
// snapshot when a reader asks and lets it go after 5 idle minutes (fake clock). The answer version
// and the rebuild logic depend on the kept file, not on the loaded snapshot. The tests share one
// server state and run in order.
import { test } from "node:test";
import assert from "node:assert/strict";
import fs from "fs";
import path from "path";
import { initDB } from "../src/db";
import { dataDir } from "../src/infra/paths";
import { loadSettings, saveSetting } from "../src/config/settings";
import { ContentMeta } from "../src/models/ContentMeta";
import { writeGenres } from "../src/infra/storage";
import { xtreamCache } from "../src/services/xtreamCache";
import { catalogAnswerVersion } from "../src/infra/answerVersion";
import { peopleIndexReady, loadPeopleSource } from "../src/content/peopleSearch";
import { buildSnapshotInProcess, processBuildRunning } from "../src/content/catalog/buildProcess";
import { allCategoryOf } from "../src/content/catalog/all";
import { titleRows } from "../src/content/catalog/cards";
import { sequelize } from "../src/db";
import {
  startCatalogSnapshot, rebuildCatalogSnapshot, rebuildCatalogSoon, catalogSnapshot, keptCatalog, keptCatalogVersion, heldCatalog, loadCatalog,
  checkCatalogIdle, setCatalogClockForTest, setHoldAllowedForTest, setChildBuildForTest, catalogStatus,
} from "../src/content/catalog/store";

const MIN = 60_000;
let now = 1_000_000;
let builds = 0, fail = false, hold = 0;
const sleep = (ms: number) => new Promise((r) => setTimeout(r, ms));
/** Lets a loaded snapshot go (held on demand, idle for long enough). */
const dropIdle = () => { now += 10 * MIN; checkCatalogIdle(); };

test("start: a kept file gives the version while Node holds nothing; a switch rebuilds; idle drops", async () => {
  await initDB();
  await loadSettings();
  setHoldAllowedForTest(true); // no front door in a test
  await saveSetting("catalogSnapshot", true);
  await saveSetting("catalogHold", "onDemand");
  setChildBuildForTest(async (input, dir, opts) => { builds++; if (fail) throw new Error("child exited 1: test"); return buildSnapshotInProcess(input, dir, { ...opts, holdBeforeRenameMs: hold }); });
  await ContentMeta.upsert({ id: "movie_1", type: "movie", name: "One", portalCategoryId: "1", groupKey: "movie:one", enrichedAt: new Date() } as any);
  setCatalogClockForTest(() => now);

  // Finding 1: no snapshot in memory, a usable file: the answer version still exists.
  await startCatalogSnapshot();
  const kept = keptCatalog()!;
  assert.equal(catalogSnapshot(), null, "built and kept as a file, not loaded");
  assert.ok(kept && fs.existsSync(kept.file));
  assert.ok(await catalogAnswerVersion(), "the stamp carries a version while Node holds nothing");
  assert.equal(peopleIndexReady(), false, "people data is not loaded yet");

  // Finding 2: a profile switch rebuilds even though nothing is loaded.
  rebuildCatalogSoon("profile switch");
  await rebuildCatalogSnapshot("join");
  assert.equal(catalogStatus().reason, "profile switch");
  assert.equal(catalogSnapshot(), null);

  // Loaded on demand (people search shares the load), kept while used, dropped after 5 idle minutes.
  await loadPeopleSource();
  assert.ok(catalogSnapshot(), "loaded for the reader");
  assert.equal(peopleIndexReady(), true);
  now += 4 * MIN;
  checkCatalogIdle();
  assert.ok(catalogSnapshot(), "4 idle minutes: still held");
  await loadCatalog(); // used again: the idle time starts over
  now += 4 * MIN;
  checkCatalogIdle();
  assert.ok(catalogSnapshot(), "4 minutes after the last use: still held");
  now += 2 * MIN;
  checkCatalogIdle();
  assert.equal(catalogSnapshot(), null, "dropped after 5 idle minutes");
  assert.equal(keptCatalogVersion(), keptCatalog()!.version);
  assert.ok(await catalogAnswerVersion());
  assert.equal(peopleIndexReady(), false);

  // Setting changes apply at once, both ways.
  assert.ok(await loadCatalog());
  await saveSetting("catalogHold", "always");
  await loadCatalog();
  now += 10 * MIN;
  checkCatalogIdle();
  assert.ok(catalogSnapshot(), "always: never dropped");
  await saveSetting("catalogHold", "onDemand");
  assert.equal(catalogSnapshot(), null, "on demand again: let go at once");
});

test("a broken file is refused and rebuilt once, not in a loop; a read error is not a bad file", async () => {
  await saveSetting("catalogBuild", "process");
  builds = 0;
  const cut = () => fs.truncateSync(keptCatalog()!.file, Math.floor(keptCatalog()!.bytes * 0.9));
  cut();
  assert.ok(await loadCatalog(), "rebuilt and loaded");
  assert.equal(builds, 1, "one rebuild");
  dropIdle();
  fail = true;
  cut();
  await assert.rejects(loadCatalog(), /not available/);
  assert.equal(builds, 2);
  assert.equal(heldCatalog(), null, "no usable file, no version");
  assert.equal(await catalogAnswerVersion(), null);
  await assert.rejects(loadCatalog(), /not available/);
  assert.equal(builds, 2, "no second build within the retry gap");
  fail = false;
  await saveSetting("catalogBuild", "worker");
  await rebuildCatalogSnapshot("recover");
  assert.ok(keptCatalog());
});

test("a routine build is stopped for a reader, which gets the old file; nothing restarts it before the reader", async () => {
  await saveSetting("catalogBuild", "process");
  builds = 0; hold = 30_000;
  void rebuildCatalogSnapshot("changes");
  for (let i = 0; i < 500 && !processBuildRunning(); i++) await sleep(10);
  assert.ok(processBuildRunning(), "the child is running");
  const before = keptCatalog()!.builtAt;
  const snap = await loadCatalog();
  hold = 0;
  assert.ok(snap, "the reader got the snapshot");
  assert.equal(snap!.builtAt, before, "from the old file");
  assert.equal(builds, 1, "the stopped build was not started again");
  assert.equal(keptCatalog()!.builtAt, before);
  await saveSetting("catalogBuild", "worker");
});

test("a reader that arrives during a profile-switch build waits for it and gets the new file", async () => {
  dropIdle();
  const before = keptCatalog()!.builtAt;
  const build = rebuildCatalogSnapshot("profile switch");
  const snap = await loadCatalog();
  await build;
  assert.notEqual(keptCatalog()!.builtAt, before, "a new file was built");
  assert.equal(snap!.builtAt, keptCatalog()!.builtAt, "the reader loaded the new one, not the old");
});

test("a load that holds the lock keeps its snapshot when a build is queued behind it", async () => {
  dropIdle();
  assert.equal(catalogSnapshot(), null);
  const old = keptCatalog()!.builtAt;
  const load = loadCatalog();
  await new Promise((r) => setImmediate(r)); // the load has the lock and is reading the file
  const build = rebuildCatalogSnapshot("profile switch");
  const snap = await load;
  await build;
  assert.ok(snap, "the reader got what it loaded, even though the build dropped it right after");
  assert.equal(snap!.builtAt, old);
  assert.equal(catalogSnapshot(), null, "the build dropped it");
  assert.notEqual(keptCatalog()!.builtAt, old);
});

test("held always, a file that cannot be written: the snapshot still counts for the version and the rebuild logic", async () => {
  await saveSetting("catalogHold", "always");
  await loadCatalog();
  await ContentMeta.upsert({ id: "movie_2", type: "movie", name: "Two", portalCategoryId: "1", groupKey: "movie:two", enrichedAt: new Date() } as any);
  const dir = path.join(dataDir, "catalog");
  fs.rmSync(dir, { recursive: true, force: true });
  fs.writeFileSync(dir, "not a folder"); // the snapshot folder cannot be made
  try {
    const oldKept = keptCatalogVersion();
    await rebuildCatalogSnapshot("write fails");
    const snap = catalogSnapshot()!;
    assert.ok(snap && snap.version > (oldKept ?? -1), "the new snapshot is held");
    assert.equal(keptCatalogVersion(), oldKept, "no new file");
    assert.equal(heldCatalog()!.version, snap.version, "the newer of the two");
    assert.ok(await catalogAnswerVersion(), "the version stays");
    rebuildCatalogSoon("soon");
    await rebuildCatalogSnapshot("join");
    assert.equal(catalogStatus().reason, "soon", "a rebuild can still be asked for");
  } finally {
    fs.rmSync(dir, { force: true });
  }
  await rebuildCatalogSnapshot("restore");
  assert.ok(keptCatalog() && fs.existsSync(keptCatalog()!.file));
});

test("held on demand: a title's category and the cards come from the database, no snapshot is loaded", async () => {
  await saveSetting("catalogHold", "onDemand");
  assert.equal(catalogSnapshot(), null, "dropped by the switch");
  await writeGenres([{ id: "1", title: "Action", number: 1 }], "movie");
  await xtreamCache.set("vod_streams_1", [{ stream_id: 1, name: "One" }, { stream_id: 2, name: "Other" }]);
  assert.equal(await allCategoryOf("movie", 1, undefined), "1");
  assert.equal(catalogSnapshot(), null, "not loaded for it");
  // Cards: a change the change log did not see. A snapshot would answer the old name.
  assert.equal((await titleRows(["movie_1"])).rows.get("movie_1").name, "One");
  const snap = await loadCatalog();
  assert.ok(snap);
  await sequelize.query("DROP TRIGGER IF EXISTS trg_catalog_content_meta_update");
  await sequelize.query("UPDATE content_meta SET name = 'Changed' WHERE id = 'movie_1'");
  assert.equal((await titleRows(["movie_1"])).rows.get("movie_1").name, "Changed", "read from the database although a snapshot is loaded");
});
