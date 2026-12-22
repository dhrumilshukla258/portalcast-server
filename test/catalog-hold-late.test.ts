// Switching the snapshot on without a restart: nothing was started (no change log), so a reader gets
// no snapshot and no version exists (a version 0 that never moves must not be published).
import { test } from "node:test";
import assert from "node:assert/strict";
import { initDB } from "../src/db";
import { loadSettings, saveSetting } from "../src/config/settings";
import { catalogAnswerVersion } from "../src/infra/answerVersion";
import { startCatalogSnapshot, loadCatalog, setHoldAllowedForTest } from "../src/content/catalog/store";

test("snapshot switched on after start: no snapshot, no version", async () => {
  await initDB();
  await loadSettings();
  setHoldAllowedForTest(true);
  await startCatalogSnapshot(); // off: nothing started
  await saveSetting("catalogSnapshot", true);
  await saveSetting("catalogHold", "onDemand");
  assert.equal(await loadCatalog(), null);
  assert.equal(await catalogAnswerVersion(), null);
});
