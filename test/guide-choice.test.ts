// The guide an admin chose for a channel (content/guideChoice.ts), as Node's guide shows it: at once, for Live TV
// and Sports alike, and gone at once when it is taken back. The answers are recorded in rust/tests/cases/guide.json.
import { before, test } from "node:test";
import assert from "node:assert/strict";
import { initDB, sequelize } from "../src/db";
import { writeChannels, writeEpgCache } from "../src/infra/storage";
import { forEachProgramme, getEpgSnapshot, getWindowForIds, programmesOf } from "../src/content/epgServe";
import { fetchAndCacheEpg, fetchDueGuides } from "../src/content/epg";
import { guideRefused } from "../src/content/guideWait";
import { SystemConfig } from "../src/models/SystemConfig";
import { serverManager } from "../src/serverManager";
import { dueGuides, guideSources, shownGuides, unseenGuides } from "../src/content/guideChoice";

// The waits go by performance.now (infra/monotonic.ts).
let shift = 0;
const elapsed = performance.now.bind(performance);
performance.now = () => elapsed() + shift;
const later = (minutes: number) => { shift += minutes * 60_000; };

const now = Math.floor(Date.now() / 1000);
const show = (name: string) => [{ name, start_timestamp: now - 60, stop_timestamp: now + 7200 }];

before(async () => {
  await initDB();
  await writeChannels(["1", "2", "3"].map((id) => ({ id, name: `Channel ${id}`, cmd: "c", tv_genre_id: "1" })));
  await writeEpgCache({ timestamp: new Date(), data: { "1": show("One"), "2": show("Two") } });
});

const choose = (channel: string, other: string | null) => sequelize.query(
  "INSERT INTO content_overrides (item_key, item_type, hidden, target_category_id, createdAt, updatedAt) VALUES (?, 'guide', 0, ?, '', '')",
  { replacements: [`guide_${channel}`, other] },
);

test("a choice counts for every reader at once, and the stored guide stays", async () => {
  const seen = async () => {
    const snap = (await getEpgSnapshot())!;
    const all: string[] = [];
    await forEachProgramme(snap, now, now + 1, (channel, name) => all.push(`${channel} ${name}`));
    const window = JSON.parse(getWindowForIds(snap, 6, ["1", "2", "3"]).raw.toString()).data;
    assert.deepEqual(Object.entries<any>(window).map(([channel, list]) => `${channel} ${list[0].name}`).sort(), [...all].sort());
    return { all, key: snap.rowKey, snap };
  };
  const own = await seen();
  assert.deepEqual(own.all, ["1 One", "2 Two"]);
  await choose("1", null);
  await choose("3", "2");
  const chosen = await seen();
  assert.deepEqual(chosen.all, ["2 Two", "3 Two"]);
  assert.notEqual(chosen.key, own.key);
  // What a refresh keeps for a channel it does not ask for is the channel's own.
  assert.equal(programmesOf(chosen.snap, "1")[0].name, "One");
  await sequelize.query("DELETE FROM content_overrides WHERE item_type = 'guide'");
  const back = await seen();
  assert.deepEqual([back.all, back.key], [own.all, own.key]);
});

test("a guide that is seen again and has run out is asked for alone, once", async () => {
  const over = [{ name: "Over", start_timestamp: now - 9000, stop_timestamp: now - 7200 }];
  const timestamp = new Date(Date.now() - 3600_000);
  await writeEpgCache({ timestamp, data: { "1": over, "2": show("Two"), "3": over } });
  let refuses = true;
  const asked: string[] = [];
  (serverManager as any).getProvider = () => ({ getEPG: async (id: string) => {
    asked.push(id);
    if (refuses) throw new Error("refused");
    return { js: show(`New ${id}`) };
  } });
  // 1 has run out, 2 has not, 77 is no channel. 3 has run out, too, but nobody chose anything for it.
  for (const id of ["1", "2", "77"]) await sequelize.query("INSERT INTO system_config (key, value, createdAt, updatedAt) VALUES (?, 'true', '', '')", { replacements: [`epg_due_none_${id}`] });
  guideRefused(undefined, true);
  await fetchDueGuides();
  assert.deepEqual(asked, [], "not while the wait after a refused refresh goes on");
  later(31);
  await fetchDueGuides();
  assert.deepEqual([asked, await dueGuides(undefined)], [["1"], ["1"]], "refused: it stays due");
  refuses = false;
  later(29);
  await fetchDueGuides();
  assert.deepEqual(asked, ["1"], "not twice within half an hour");
  later(2);
  await fetchDueGuides();
  await fetchDueGuides();
  assert.deepEqual([asked, await dueGuides(undefined)], [["1", "1"], []]);
  const snap = (await getEpgSnapshot())!;
  assert.deepEqual(["1", "2", "3"].map((id) => programmesOf(snap, id)[0]?.name), ["New 1", "Two", undefined]);
  assert.equal(snap.timestamp.getTime(), timestamp.getTime(), "the next refresh comes when it would");
});

test("after a refresh a due guide is not asked for again at once, and its empty answer does not count", async () => {
  process.env.EPG_FETCH_BATCH_DELAY_MS = "0";
  const asked: string[] = [];
  (serverManager as any).getProvider = () => ({ getEPG: async (id: string) => { asked.push(id); return { js: id === "1" ? [] : show(id) }; } });
  await sequelize.query("INSERT INTO system_config (key, value, createdAt, updatedAt) VALUES ('epg_due_none_1', 'true', '', '')");
  await fetchAndCacheEpg({ full: true });
  assert.equal(asked.filter((id) => id === "1").length, 1);
  assert.deepEqual(await dueGuides(undefined), ["1"]);
  const noted = async () => ((await SystemConfig.findByPk("epg_empty_none"))!.value as any)["1"];
  const before = await noted();
  assert.equal(before[0], 1);
  later(31);
  await fetchDueGuides();
  assert.equal(asked.filter((id) => id === "1").length, 2);
  assert.deepEqual([await dueGuides(undefined), await noted()], [[], before]);
});

test("one step, never a circle", () => {
  const choices = [{ channel: "1", other: "2" }, { channel: "2", other: "1" }, { channel: "3", other: "1" }, { channel: "4", other: null }];
  assert.deepEqual(shownGuides(["1", "2", "3", "4"], choices), [["1", 1], ["2", 0], ["3", 0]]);
  const sources = guideSources(choices, () => true);
  assert.deepEqual([...unseenGuides(choices, sources)], ["3", "4"]);
  // Where 1 is not shown itself, nobody needs 2's guide for it.
  assert.deepEqual([...guideSources(choices, (id) => id !== "1")], ["1"]);
});
