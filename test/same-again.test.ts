// Storing what is stored already (a library scan does it for every title) is no change of the catalog.
import { test } from "node:test";
import assert from "node:assert/strict";
import { initDB, sequelize } from "../src/db";
import { loadSettings } from "../src/config/settings";
import { latestChange, setChangeCapture } from "../src/content/catalog/changes";
import { peopleOf, storePeople, type PersonEntry } from "../src/content/people";
import { replaceTags } from "../src/content/tags";
import { ContentGenre } from "../src/models/ContentGenre";
import { ContentMeta } from "../src/models/ContentMeta";

test("the same tags and the same cast stored again log no change; different ones do", async () => {
  await initDB();
  await loadSettings();
  await setChangeCapture(sequelize, true);
  await ContentMeta.create({ id: "movie_L1", type: "movie", name: "Amber Tide" } as any);
  const tags = async () => ((await ContentGenre.findAll({ where: { contentId: "movie_L1" }, order: [["id", "ASC"]], raw: true })) as any[]).map((r) => [r.value, !!r.isRepresentative]);
  const person = (name: string, order: number, more: Partial<PersonEntry> = {}): PersonEntry => ({ kind: "cast", name, role: null, order, tmdbPersonId: null, photo: null, ...more });
  const cast = [person("Ann Actor", 0, { role: "Captain" }), person("Ben Player", 1, { tmdbPersonId: 7 }), person("Ann Actor", 0, { kind: "director" })];
  const names = async () => (await peopleOf(["movie_L1"])).map((p) => `${p.kind} ${p.name} ${p.role ?? "-"}`).sort();

  await replaceTags(ContentGenre, "movie_L1", ["Drama", "Comedy", "Drama"]);
  await storePeople("movie_L1", cast);
  await ContentGenre.update({ isRepresentative: true }, { where: { contentId: "movie_L1" } });
  const before = [await latestChange(sequelize), await tags(), await names()];
  assert.deepEqual(before[1], [["Drama", true], ["Comedy", true]]);
  assert.equal((before[2] as string[]).length, 3);

  await replaceTags(ContentGenre, "movie_L1", ["Drama", " Comedy "]);
  await storePeople("movie_L1", cast);
  assert.deepEqual([await latestChange(sequelize), await tags(), await names()], before);

  let last = before[0] as number;
  const moved = async (what: string) => { const now = await latestChange(sequelize); assert.ok(now > last, what); last = now; };
  await replaceTags(ContentGenre, "movie_L1", ["Comedy", "Drama"]);
  await moved("another order");
  await replaceTags(ContentGenre, "movie_L1", []);
  await moved("none");
  assert.deepEqual(await tags(), []);
  await storePeople("movie_L1", [person("Ann Actor", 0, { role: "Pilot" }), ...cast.slice(1)]);
  await moved("another role");
  assert.ok((await names()).includes("cast Ann Actor Pilot"));
  await storePeople("movie_L1", []);
  await moved("nobody");
  assert.deepEqual(await names(), []);
});
