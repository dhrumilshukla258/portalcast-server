// The guide an admin chose for a channel (content/guideChoice.ts), as Node's guide shows it: at once, for Live TV
// and Sports alike, and gone at once when it is taken back. The answers are recorded in rust/tests/cases/guide.json.
import { before, test } from "node:test";
import assert from "node:assert/strict";
import { initDB, sequelize } from "../src/db";
import { writeChannels, writeEpgCache } from "../src/infra/storage";
import { forEachProgramme, getEpgSnapshot, getWindowForIds, programmesOf } from "../src/content/epgServe";
import { shownGuides, unseenGuides } from "../src/content/guideChoice";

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

test("one step, never a circle", () => {
  const choices = [{ channel: "1", other: "2" }, { channel: "2", other: "1" }, { channel: "3", other: "1" }, { channel: "4", other: null }];
  assert.deepEqual(shownGuides(["1", "2", "3", "4"], choices), [["1", 1], ["2", 0], ["3", 0]]);
  assert.deepEqual([...unseenGuides(choices)], ["3", "4"]);
});
