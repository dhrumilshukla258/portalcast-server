// When waiting changes are worth a new snapshot file (content/catalog/changes.ts isWorthAFile, store.ts isBuildDue).
import { test } from "node:test";
import assert from "node:assert/strict";
import { initDB } from "../src/db";
import { loadSettings, saveSetting } from "../src/config/settings";
import { isWorthAFile, type Waiting } from "../src/content/catalog/changes";
import { catalogStatus, heldCatalog, peopleBehind, pollCatalogForTest, startCatalogSnapshot } from "../src/content/catalog/store";
import { ContentMeta } from "../src/models/ContentMeta";

// The same table as catalog_keeper.rs a_real_share_of_the_file_is_worth_a_new_one.
test("a real share of the file is worth a new one", () => {
  const none: Waiting = { listBytes: 0, categories: 0, people: 0, credits: 0, titles: 0 };
  const worth = (w: Partial<Waiting>) => isWorthAFile({ ...none, ...w }, { copies: 1000, people: 4000 });
  assert.equal(worth({}), false);
  assert.deepEqual([worth({ listBytes: 1_999_999 }), worth({ listBytes: 2_000_000 }), worth({ categories: 1 })], [false, true, true]);
  assert.deepEqual([worth({ people: 199 }), worth({ people: 200 })], [false, true]);
  assert.deepEqual([worth({ credits: 49 }), worth({ credits: 50 })], [false, true]);
  assert.deepEqual([worth({ titles: 249 }), worth({ titles: 250 })], [false, true]);
  // An empty file: anything it could hold.
  assert.equal(isWorthAFile(none, {}), false);
  assert.equal(isWorthAFile({ ...none, people: 1 }, {}), true);
});

test("a small change waits until the file is 12 hours old; a real share does not", async () => {
  await initDB();
  await loadSettings();
  const title = (id: number, rating: number) =>
    ContentMeta.upsert({ id: `movie_${id}`, type: "movie", name: `Title ${id}`, portalCategoryId: "1", groupKey: `movie:${id}`, rating } as any);
  for (let id = 1; id <= 20; id++) await title(id, 5);
  await saveSetting("catalogSnapshot", true);
  await startCatalogSnapshot();
  const now = Date.now;
  let ahead = 0;
  Date.now = () => now() + ahead;
  const version = () => heldCatalog()?.version;
  /** Looks as the timer would, over this many minutes. */
  const pass = async (minutes: number) => { for (let m = 0; m < minutes; m += 2) { ahead += 2 * 60_000; await pollCatalogForTest(); } };
  try {
    const first = version();
    assert.ok(first !== undefined);
    await title(1, 6);
    await pass(120);
    assert.equal(version(), first, "one title of twenty waits");
    assert.equal(await peopleBehind(), true, "people answers are not kept for a year meanwhile");
    for (let id = 1; id <= 5; id++) await title(id, 7);
    await pass(6);
    const second = version()!;
    assert.ok(second > first, "a quarter of the titles does not");
    assert.equal(catalogStatus().reason, "changes");
    assert.equal(await peopleBehind(), false);

    await title(1, 8);
    await pass(60);
    assert.equal(version(), second);
    await pass(12 * 60);
    assert.ok(version()! > second, "the file was 12 hours old");
  } finally {
    Date.now = now;
  }
});
