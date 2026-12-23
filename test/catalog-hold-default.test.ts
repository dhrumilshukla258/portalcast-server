// With nothing saved, the catalog's copy is built by the Rust program where there is one, else in the worker, and
// is held on demand behind the front door (the start reads only the
// file's header) and always everywhere else; Admin's `always` is the way back, at once.
import { test } from "node:test";
import assert from "node:assert/strict";
import path from "path";
import { databasePath, initDB } from "../src/db";
import { dataDir } from "../src/infra/paths";
import { loadSettings, saveSetting } from "../src/config/settings";
import { setChangeCapture } from "../src/content/catalog/changes";
import { buildSnapshotInProcess, setRustBuildProgramForTest } from "../src/content/catalog/buildProcess";
import { sequelize } from "../src/db";
import { COPY_COLUMNS, catalogHeldText, catalogSnapshot, catalogStatus, rebuildCatalogSnapshot, holdOnDemand, keptCatalog, loadCatalog, setHoldAllowedForTest, startCatalogSnapshot } from "../src/content/catalog/store";

test("held on demand by default behind the front door, always elsewhere and when an admin says so", async () => {
  await initDB();
  await loadSettings();
  await saveSetting("catalogSnapshot", true);
  assert.equal(holdOnDemand(), false, "no front door");
  setHoldAllowedForTest(true);
  assert.equal(holdOnDemand(), true);

  await setChangeCapture(sequelize, true);
  const made = await buildSnapshotInProcess({ dbPath: databasePath, copyColumns: COPY_COLUMNS, genres: { movie: [], series: [] } }, path.join(dataDir, "catalog"));
  await startCatalogSnapshot();
  assert.equal(keptCatalog()!.version, made.version);
  assert.equal(catalogSnapshot(), null, "the start loads nothing");
  assert.match(catalogHeldText(), /on demand, not loaded/);

  await saveSetting("catalogHold", "always");
  assert.ok(await loadCatalog());
  assert.equal(holdOnDemand(), false);
  assert.ok(catalogSnapshot());
  assert.match(catalogHeldText(), /always, loaded/);
});

test("built by the Rust program by default, in the worker where there is none; what an admin chose stays", async () => {
  const builtBy = async () => { await rebuildCatalogSnapshot("test"); return catalogStatus().build; };
  setRustBuildProgramForTest(null);
  assert.equal(await builtBy(), "worker");
  // One that fails: it was asked, and Node's child builds in its place.
  setRustBuildProgramForTest([process.execPath, "-e", "process.exit(1)"]);
  assert.equal(await builtBy(), "process");
  await saveSetting("catalogBuild", "worker");
  assert.equal(await builtBy(), "worker");
});
