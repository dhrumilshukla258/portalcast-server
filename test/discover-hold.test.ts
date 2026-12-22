// Setting discoverHold = onDemand (content/discoverHold.ts): behind the Rust front door Discover's
// index and Home's facts are built when a request needs them, never ahead, and let go after 10 idle
// minutes, with the same answers. Kept always (and without the front door) nothing changes. The
// tests share one server state and run in order.
import { test, mock } from "node:test";
import assert from "node:assert/strict";
import axios from "axios";
import { initDB } from "../src/db";
import { loadSettings, saveSetting } from "../src/config/settings";
import { ContentMeta } from "../src/models/ContentMeta";
import { ContentGenre } from "../src/models/ContentGenre";
import { discoverOnDemand, setDiscoverHoldAllowedForTest, sweepHeld, HOLD_IDLE_MS } from "../src/content/discoverHold";
import { browse, discoverIndexHeld, facetsFor, getDiscoverIndex, primeDiscoverIndex, titlesPerCategory, type DiscoverIndex } from "../src/content/discoverIndex";
import { titleFactsHeld } from "../src/content/homeThemes";
import { homeRows, homeVersionOf, markHomeStale, primeHomeFacts } from "../src/content/home";
import { clearDiscoverCache, onDiscoverCacheClear } from "../src/services/discoverCache";
import { bumpAnswerInputs, catalogAnswerVersion } from "../src/infra/answerVersion";
import { catalogChanges, checkHeldByFront, keptCatalog, startCatalogSnapshot, type HeldByFront } from "../src/content/catalog/store";
import { heldCategoryLists, peekCategoryList, putCategoryList } from "../src/content/categoryLists";
import { heldSearchIndexes, searchCatalog } from "../src/content/searchIndex";
import { xtreamCache, xtreamMemChars } from "../src/services/xtreamCache";
import fs from "fs";
import path from "path";

const sleep = (ms: number) => new Promise((r) => setTimeout(r, ms));
const later = () => sweepHeld(Date.now() + HOLD_IDLE_MS + 1000);
const plain = (i: DiscoverIndex) => ({ ...i, builtAt: 0 });

async function title(n: number, category: string, genre: string) {
  await ContentMeta.upsert({ id: `movie_${n}`, type: "movie", name: `Title ${n}`, portalCategoryId: category, groupKey: `movie:t${n}`, tmdbId: 100 + n, isRepresentative: true, originalLanguage: "en", enrichedAt: new Date(1_700_000_000_000 + n * 1000) } as any);
  await ContentGenre.create({ contentId: `movie_${n}`, value: genre, isRepresentative: true } as any);
}

test("nothing is built at start or after a clear, and what hangs on a clear still runs", async () => {
  mock.method(axios, "get", async () => { throw new Error("no network in tests"); });
  await initDB();
  await loadSettings();
  await saveSetting("catalogSnapshot", true);
  assert.equal(discoverOnDemand(), false, "without the front door: kept, whatever the setting says");
  setDiscoverHoldAllowedForTest(true);
  assert.equal(discoverOnDemand(), true, "the default behind the front door");
  await saveSetting("catalogSnapshot", false);
  assert.equal(discoverOnDemand(), false, "catalog off: Rust leaves these routes here, so all is kept");
  await saveSetting("catalogSnapshot", true);
  for (let n = 1; n <= 8; n++) await title(n, n <= 5 ? "10" : "11", n % 2 ? "Drama" : "Comedy");
  await startCatalogSnapshot();

  onDiscoverCacheClear(markHomeStale);
  onDiscoverCacheClear(bumpAnswerInputs);
  primeDiscoverIndex();
  primeHomeFacts();
  const home = homeVersionOf(1, 1), version = await catalogAnswerVersion();
  assert.ok(version);
  clearDiscoverCache();
  assert.notEqual(homeVersionOf(1, 1), home, "Home's version moves");
  assert.notEqual(await catalogAnswerVersion(), version, "the answer version moves");
  await sleep(2500); // the rebuild after a clear comes after 2 s when kept always
  assert.equal(discoverIndexHeld(), false);
  assert.equal(titleFactsHeld(), false);
});

test("Admin's titles per category are counted without the index, and again when the catalog changes", async () => {
  const counts = await titlesPerCategory();
  assert.equal(discoverIndexHeld(), false, "no index for it");
  assert.deepEqual([...counts].sort(), [["movie:10", 5], ["movie:11", 3]]);
  assert.equal(await titlesPerCategory(), counts, "kept while nothing changes");
  await title(9, "11", "Drama");
  await catalogChanges(); // what the 5 s poll does: sees the change
  assert.equal((await titlesPerCategory()).get("movie:11"), 4);
  assert.deepEqual([...(await titlesPerCategory())].sort(), [...(await getDiscoverIndex()).categoryCounts].sort(), "the index's own numbers");
});

test("the same answers after it was dropped and built again; Home's facts go with it", async () => {
  const answers = async () => {
    const idx = await getDiscoverIndex();
    const { rows, genreOrder } = await homeRows(1, 1, "all");
    return { index: plain(idx), facets: facetsFor(idx), drama: browse(idx, { tags: [{ kind: "genre", value: "Drama" }], hidden: new Set(), page: 1, pageSize: 3 }), rows, genreOrder };
  };
  const first = await answers();
  assert.equal(first.drama.total, 5);
  assert.ok(discoverIndexHeld() && titleFactsHeld());
  sweepHeld(Date.now() + HOLD_IDLE_MS - 60_000);
  assert.ok(discoverIndexHeld(), "9 idle minutes: still held");
  later();
  assert.equal(discoverIndexHeld(), false);
  assert.equal(titleFactsHeld(), false);
  markHomeStale(); // the kept rows must not hide a difference
  await homeRows(1, 1, "all");
  for (let i = 0; i < 100 && (await homeRows(1, 1, "all")).stale; i++) await sleep(20);
  const again = await answers();
  assert.deepEqual(again, first);
});

test("a build that began before a clear is not kept, and nobody who asks after the clear gets it", async () => {
  clearDiscoverCache();
  const before = getDiscoverIndex();
  await title(20, "10", "Western");
  clearDiscoverCache();
  const after = getDiscoverIndex();
  const old = await before, fresh = await after;
  assert.notEqual(fresh, old);
  assert.ok(fresh.rankOf.has("movie_20"));
  assert.equal(await getDiscoverIndex(), fresh, "the later one is held");
});

test("prepared lists, search indexes and list texts go when their time is over", async () => {
  putCategoryList("movie:10", "vod_streams_10", [{ id: 1 }]);
  searchCatalog("movie:10", [{ id: 1, name: "One" }], "one");
  await xtreamCache.set("vod_streams_10", [{ stream_id: 1, name: "One" }]);
  assert.ok(heldSearchIndexes() > 0 && xtreamMemChars() > 0);
  later();
  assert.equal(heldCategoryLists(), 0);
  assert.equal(heldSearchIndexes(), 0);
  sweepHeld(Date.now() + 31 * 60_000);
  assert.equal(xtreamMemChars(), 0);
  assert.equal((await xtreamCache.get<any[]>("vod_streams_10"))!.length, 1, "read again from the database");
});

test("a file Rust cannot open is built again once, not in a loop", async () => {
  const said = (ok: boolean): HeldByFront => {
    const file = keptCatalog()!.file, st = fs.statSync(file);
    return { file: path.basename(file), bytes: st.size, modifiedMs: Math.floor(st.mtimeMs), ok, ...(ok ? {} : { error: "snapshot checksum mismatch" }) };
  };
  const built = () => keptCatalog()!.builtAt;
  const first = built();
  await checkHeldByFront(async () => { throw new Error("no such route"); });
  await checkHeldByFront(async () => null);
  await checkHeldByFront(async () => ({ ...said(false), file: `other-${said(false).file}` }));
  await checkHeldByFront(async () => ({ ...said(false), modifiedMs: 1 }));
  assert.equal(built(), first, "no answer, or about another file: nothing");
  await checkHeldByFront(async () => said(false));
  const second = built();
  assert.notEqual(second, first, "built again");
  await checkHeldByFront(async () => said(false));
  await checkHeldByFront(async () => said(false));
  assert.equal(built(), second, "refused again: not a second time");
  await checkHeldByFront(async () => said(true));
  await checkHeldByFront(async () => said(false));
  assert.notEqual(built(), second, "opened since: a new refusal counts again");
});

test("always: kept however long idle, and built again after a clear", async () => {
  await saveSetting("discoverHold", "always");
  await getDiscoverIndex();
  later();
  assert.ok(discoverIndexHeld());
  clearDiscoverCache();
  assert.equal(discoverIndexHeld(), false);
  for (let i = 0; i < 250 && !discoverIndexHeld(); i++) await sleep(20);
  assert.ok(discoverIndexHeld(), "rebuilt by itself");
  setDiscoverHoldAllowedForTest(null);
  await saveSetting("discoverHold", "onDemand");
  later();
  assert.ok(discoverIndexHeld(), "on demand without the front door: still kept");
  mock.restoreAll();
});
