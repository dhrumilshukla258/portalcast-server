// Background work that needs much memory takes turns (src/infra/heavyTurn.ts): one at a time, nothing
// lost, nothing held up for ever, and nothing a viewer waits for stands in line.
import { test } from "node:test";
import assert from "node:assert/strict";
import { besideHeavyTurns, inHeavyTurn, patience } from "../src/infra/heavyTurn";
import { initDB } from "../src/db";
import { loadSettings, saveSetting } from "../src/config/settings";
import { ContentMeta } from "../src/models/ContentMeta";
import { EpgCache } from "../src/models/EpgCache";
import { initialConfig } from "../src/config/server";
import { writeChannels, writeGenres } from "../src/infra/storage";
import { fetchAndCacheEpg } from "../src/content/epg";
import { AskState, enrichMovies, recleanForWords } from "../src/content/metaEnrichment";
import { onDiscoverCacheClear } from "../src/services/discoverCache";
import { serverManager } from "../src/serverManager";
import { catchupScan, getOrRefreshVodStreams, warmSeriesCache, warmVodCache } from "../src/services/xtreamCache";
import { buildSnapshotInProcess } from "../src/content/catalog/buildProcess";
import { catalogStatus, loadCatalog, pollCatalogForTest, rebuildCatalogSnapshot, rebuildCatalogSoon, setChildBuildForTest, startCatalogSnapshot } from "../src/content/catalog/store";

const sleep = (ms: number) => new Promise((r) => setTimeout(r, ms));
/** Work that lasts until `end` is called. */
function lasting() {
  let end!: () => void;
  const done = new Promise<void>((r) => { end = r; });
  return { work: () => done, end };
}

test("one at a time in the order they came; one that fails takes nobody along", async () => {
  const ran: string[] = [];
  let at = 0, most = 0;
  const job = (name: string, fails = false) => inHeavyTurn(name, async () => {
    most = Math.max(most, ++at);
    await sleep(5);
    at--;
    ran.push(name);
    if (fails) throw new Error(name);
    // Work of the same turn does not wait for itself.
    return inHeavyTurn("inside", async () => name);
  });
  const all = await Promise.allSettled([job("a"), job("b", true), job("c")]);
  assert.deepEqual(all.map((r) => r.status), ["fulfilled", "rejected", "fulfilled"]);
  assert.deepEqual(ran, ["a", "b", "c"]);
  assert.equal(most, 1);
});

test("work that hangs keeps the others waiting only so long", async () => {
  const hangs = lasting();
  const first = inHeavyTurn("hangs", hangs.work, { limitMs: 50 });
  assert.equal(await inHeavyTurn("next", async () => "ran"), "ran");
  hangs.end();
  await first;
});

test("what cannot wait starts at once, and those after it wait for it", async () => {
  const [first, urgent] = [lasting(), lasting()];
  const a = inHeavyTurn("first", first.work);
  let started = false, last = false;
  const b = besideHeavyTurns("urgent", () => { started = true; return urgent.work(); });
  const c = inHeavyTurn("last", async () => { last = true; });
  await sleep(10);
  assert.ok(started);
  first.end();
  await a;
  await sleep(10);
  assert.equal(last, false, "the urgent one is still at work");
  urgent.end();
  await Promise.all([b, c]);
  assert.ok(last);
});

test("a pass waits only so long for all its turns together", async () => {
  const long = lasting();
  const held = inHeavyTurn("long", long.work);
  const pass = patience(60);
  const since = performance.now();
  for (let i = 0; i < 50; i++) await inHeavyTurn("a list", async () => undefined, { pass });
  assert.ok(performance.now() - since >= 50, "it waited at first");
  assert.equal(pass.leftMs, 0, "once, not fifty times");
  long.end();
  await held;
});

/** With other heavy work going on `work` does not begin, while an opened category is answered; then it runs. */
async function waitsItsTurn(what: string, work: () => Promise<unknown>, hasBegun: () => boolean | Promise<boolean>) {
  const other = lasting();
  const held = inHeavyTurn("other", other.work);
  const done = work();
  await sleep(100);
  assert.equal(await hasBegun(), false, `${what} waits`);
  assert.equal((await getOrRefreshVodStreams("1")).length, 1, `a viewer does not wait beside ${what}`);
  other.end();
  await Promise.all([held, done]);
  assert.equal(await hasBegun(), true, `${what} ran`);
}

test("the warm-ups of films and series read one category at a time between them", async () => {
  await initDB();
  await loadSettings();
  await writeGenres([{ id: "1", title: "One", number: 1 }, { id: "2", title: "Two", number: 2 }], "movie");
  await writeGenres([{ id: "3", title: "Three", number: 1 }, { id: "4", title: "Four", number: 2 }], "series");
  let at = 0, most = 0;
  const asked = new Set<string>();
  (serverManager as any).getProvider = () => ({
    getMovies: async ({ category, page }: any) => {
      most = Math.max(most, ++at);
      asked.add(String(category));
      await sleep(5);
      at--;
      return { js: { data: page === 1 ? [{ id: `${category}0`, name: `Title ${category}` }] : [] } };
    },
  });
  await Promise.all([warmVodCache(), warmSeriesCache()]);
  assert.deepEqual([...asked].sort(), ["1", "2", "3", "4"], "no category was left out");
  assert.equal(most, 1);
});

test("comparison, enrichment, re-grouping and guide begin only in their turn; an opened category does not wait", async () => {
  let begun = false;
  const spy = (on: any, name: string) => {
    const real = on[name];
    begun = false;
    on[name] = function (...args: any[]) { begun = true; return real.apply(this, args); };
    return () => { on[name] = real; };
  };
  const provider = { getMovies: async () => { begun = true; return { js: { total_items: 1, data: [{ id: "10", name: "Title 1" }] } }; }, getEPG: async () => ({ js: [{ name: "Show", start_timestamp: 1, stop_timestamp: 4_000_000_000 }] }) };
  (serverManager as any).getProvider = () => provider;
  begun = false;
  await waitsItsTurn("the comparison", () => catchupScan(), () => begun);

  await ContentMeta.upsert({ id: "movie_10", type: "movie", name: "Title 1", portalCategoryId: "1", groupKey: "movie:old", trimmedName: "Title 1", enrichedAt: new Date() } as any);
  let back = spy(ContentMeta, "findByPk");
  await waitsItsTurn("the enrichment", () => enrichMovies(new AskState("test")), () => begun);
  back();

  back = spy(ContentMeta, "findAll");
  const regrouped = new Promise<void>((resolve) => onDiscoverCacheClear(resolve));
  await waitsItsTurn("the re-grouping", () => { recleanForWords(["zorblat"]); return regrouped; }, () => begun);
  back();

  initialConfig.groups = [];
  await writeChannels([{ id: "5", name: "Channel", cmd: "c", tv_genre_id: "1" }] as any);
  await waitsItsTurn("the guide", () => fetchAndCacheEpg(), async () => (await EpgCache.count()) > 0);
});

test("a routine catalog build waits for its turn; a viewer's load and a build that cannot wait go ahead", async () => {
  const now = Date.now;
  let ahead = 0;
  Date.now = () => now() + ahead;
  try {
    await saveSetting("catalogSnapshot", true);
    await startCatalogSnapshot();
    /** Ten new titles: enough of them to be worth a build (content/catalog/changes.ts isWorthAFile). */
    const change = async (id: number) => {
      for (let n = id * 100; n < id * 100 + 10; n++) await ContentMeta.upsert({ id: `movie_${n}`, type: "movie", name: `Title ${n}`, portalCategoryId: "1", groupKey: `movie:${n}`, enrichedAt: new Date() } as any);
    };
    /** Changes the catalog and looks until a build is due; the last look is not waited for. */
    const due = async (id: number) => {
      await change(id);
      ahead += 11 * 60_000;
      await pollCatalogForTest();
      ahead += 61_000;
      return { look: pollCatalogForTest() };
    };
    const first = lasting();
    const held = inHeavyTurn("other", first.work);
    const waiting = await due(1);
    await sleep(50);
    assert.notEqual(catalogStatus().reason, "changes", "in line");
    await pollCatalogForTest(); // the next looks go on and add nothing to the line
    assert.ok(await loadCatalog(), "a viewer has the snapshot meanwhile");
    await rebuildCatalogSnapshot("profile switch");
    assert.equal(catalogStatus().reason, "profile switch", "built while the other work goes on");
    first.end();
    await Promise.all([held, waiting.look]);
    assert.equal(catalogStatus().reason, "profile switch", "nothing left to build");

    const second = lasting();
    const again = inHeavyTurn("other", second.work);
    const then = await due(2);
    second.end();
    await Promise.all([again, then.look]);
    assert.equal(catalogStatus().reason, "changes", "built when its turn came");

    // A profile switch during the poll's build: its own build follows, with a place in the line of its own.
    const gates = [lasting(), lasting()];
    let builds = 0;
    setChildBuildForTest(async (input, dir, opts) => { await gates[builds++].work(); return buildSnapshotInProcess(input, dir, opts); });
    await saveSetting("catalogBuild", "process");
    const until = async (n: number) => { while (builds < n) await sleep(5); };
    const third = await due(3);
    await until(1);
    rebuildCatalogSoon("profile switch");
    gates[0].end();
    await third.look;
    await until(2);
    let later = false;
    const after = inHeavyTurn("after", async () => { later = true; });
    await sleep(20);
    assert.equal(later, false, "the build that follows is waited for");
    gates[1].end();
    await after;
    assert.equal(catalogStatus().reason, "profile switch");
  } finally {
    Date.now = now;
  }
});
