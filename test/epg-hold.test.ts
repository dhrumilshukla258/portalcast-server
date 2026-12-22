// Behind the Rust front door the guide is held in Node only while something in Node asks for it
// (content/epgServe.ts): never built ahead, dropped after 5 idle minutes, its time read from the
// row. Without the front door it is built after a refresh and kept.
import { test, mock } from "node:test";
import assert from "node:assert/strict";

const T0 = Date.UTC(2026, 11, 22, 10, 20, 0);
let clock = T0;

async function setup() {
  const { initDB } = await import("../src/db");
  await initDB();
  const { writeEpgCache } = await import("../src/infra/storage");
  mock.method(Date, "now", () => clock);
  const s = T0 / 1000;
  await writeEpgCache({ timestamp: new Date(T0 - 60_000), data: { "1": [{ name: "Show", start_timestamp: s, stop_timestamp: s + 3600 }] } });
  return await import("../src/content/epgServe");
}

test("on demand: held when asked, dropped when idle, never primed", async () => {
  const epg = await setup();
  epg.setEpgOnDemandForTest(true);
  epg.primeEpgSnapshot();
  await new Promise((r) => setImmediate(r));
  assert.equal(epg.heldEpgSnapshots(), 0, "a refresh does not build the guide");
  const stamp = await epg.epgGuideStamp();
  assert.equal(stamp?.timestamp.getTime(), T0 - 60_000);
  assert.equal(epg.heldEpgSnapshots(), 0, "its time is read from the row");
  const snap = await epg.getEpgSnapshot();
  assert.ok(snap);
  assert.equal(epg.heldEpgSnapshots(), 1, "held while asked for");
  clock = T0 + 4 * 60_000;
  assert.equal(epg.dropIdleSnapshots(clock), 0);
  assert.equal(await epg.getEpgSnapshot(), snap, "the same one, and used again");
  clock = T0 + 8 * 60_000;
  assert.equal(epg.dropIdleSnapshots(clock), 0, "4 minutes since the last use");
  clock = T0 + 10 * 60_000;
  assert.equal(epg.dropIdleSnapshots(clock), 1);
  assert.equal(epg.heldEpgSnapshots(), 0);
  assert.ok(await epg.getEpgSnapshot(), "asked again: built again");
  epg.dropEpgSnapshots();
  assert.equal(epg.heldEpgSnapshots(), 0, "a refresh drops the old guide");
  clock = T0 + 13 * 3600_000;
  assert.equal(await epg.epgGuideStamp(), null, "older than 12 h: none");
  clock = T0;
  epg.setEpgOnDemandForTest(null);
  mock.restoreAll();
});

test("without the front door: built after a refresh, kept, never dropped", async () => {
  const epg = await setup();
  epg.setEpgOnDemandForTest(false);
  epg.primeEpgSnapshot();
  for (let i = 0; i < 50 && epg.heldEpgSnapshots() === 0; i++) await new Promise((r) => setTimeout(r, 20));
  assert.equal(epg.heldEpgSnapshots(), 1, "built ahead");
  assert.equal(epg.dropIdleSnapshots(T0 + 3600_000), 0, "kept however long idle");
  epg.dropEpgSnapshots();
  assert.equal(epg.heldEpgSnapshots(), 1, "a refresh does not drop it");
  const stamp = await epg.epgGuideStamp();
  assert.ok(stamp && "rowKey" in stamp, "the time comes from the snapshot, as before");
  epg.setEpgOnDemandForTest(null);
  mock.restoreAll();
});
