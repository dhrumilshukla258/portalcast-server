// Held on demand, with no catalog file and none that can be written (a full disk): "All" and people search are
// answered as without the snapshot, said once in the log, and from the snapshot again once there is a file.
import { test } from "node:test";
import assert from "node:assert/strict";
import fs from "fs";
import path from "path";
import { initDB, sequelize } from "../src/db";
import { dataDir } from "../src/infra/paths";
import { logger } from "../src/infra/logger";
import { loadSettings, saveSetting } from "../src/config/settings";
import { writeGenres } from "../src/infra/storage";
import { xtreamCache } from "../src/services/xtreamCache";
import { allCategoryOf, allPage } from "../src/content/catalog/all";
import { loadPeopleSource, searchPeople } from "../src/content/peopleSearch";
import { catalogSnapshot, keptCatalog, loadCatalog, rebuildCatalogSnapshot, setHoldAllowedForTest, startCatalogSnapshot } from "../src/content/catalog/store";

test("no file and none can be made: answered all the same", async () => {
  await initDB();
  await loadSettings();
  setHoldAllowedForTest(true);
  await saveSetting("catalogSnapshot", true);
  await writeGenres([{ id: "1", title: "One", number: 1 }], "movie");
  await xtreamCache.set("vod_streams_1", [{ stream_id: 5, name: "Copper Lantern" }, { stream_id: 6, name: "Paper Comet" }]);
  await sequelize.query("INSERT INTO people (id, name) VALUES (1, 'Zoe Exemplar')");
  await sequelize.query("INSERT INTO title_people (titleKey, personId, kind, role, sortOrder) VALUES ('movie:1', 1, 'cast', 'Herself', 0)");
  const folder = path.join(dataDir, "catalog");
  fs.rmSync(folder, { recursive: true, force: true });
  fs.writeFileSync(folder, "not a folder"); // nothing can be written there

  const said: string[] = [];
  const warn = logger.warn;
  (logger as any).warn = (...args: any[]) => { said.push(String(args[0])); };
  const names = async (search?: string) => (await allPage("movie", undefined, search))!.page(0, 10).map((m: any) => m.name);
  try {
    await startCatalogSnapshot();
    assert.equal(keptCatalog(), null);
    for (let i = 0; i < 2; i++) {
      assert.deepEqual(await names(), ["Copper Lantern", "Paper Comet"]);
      assert.deepEqual(await names("comet"), ["Paper Comet"]);
      assert.equal(await allCategoryOf("movie", 5, undefined), "1");
      await loadPeopleSource();
      assert.deepEqual(searchPeople("exemplar").people.map((p) => p.name), ["Zoe Exemplar"]);
    }
    await rebuildCatalogSnapshot("still full");
    assert.equal(said.filter((line) => /none could be made/.test(line)).length, 1);
  } finally {
    (logger as any).warn = warn;
    fs.rmSync(folder, { force: true });
  }

  await rebuildCatalogSnapshot("room again");
  assert.ok(await loadCatalog());
  assert.ok(catalogSnapshot());
  assert.deepEqual(await names("comet"), ["Paper Comet"]);
});
