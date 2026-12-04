// The People rows of Movies and Shows (GET /api/v2/people?kind=movie|series, content/
// peopleSearch.ts): film people on Movies, TV people on Shows, someone in both in both, each
// ranked by their titles of that kind.
import { test } from "node:test";
import assert from "node:assert/strict";

test("people by kind: films, shows, both", async () => {
  const { initDB } = await import("../src/db");
  const { loadSettings } = await import("../src/config/settings");
  await initDB();
  await loadSettings();
  const { storePeople } = await import("../src/content/people");
  const credit = (name: string, id: number, order = 0) => ({ kind: "cast", name, role: null, order, tmdbPersonId: id, photo: `/p${id}.jpg` });
  // Ann: 4 films, 1 show. Sid: 3 shows. Bob: 3 films.
  for (const k of ["movie:1", "movie:2", "movie:3", "movie:4"]) await storePeople(k, [credit("Ann", 1), credit("Bob", 2, 1)]);
  for (const k of ["series:1", "series:2", "series:3"]) await storePeople(k, [credit("Sid", 3)]);
  await storePeople("series:1", [credit("Sid", 3), credit("Ann", 1, 1)]);

  const { buildPeopleIndex, browsePeople } = await import("../src/content/peopleSearch");
  await buildPeopleIndex();
  const names = async (kind: "all" | "movie" | "series") => (await browsePeople("all", 0, 10, undefined, kind))!.people.map((p) => p.name);

  assert.deepEqual(await names("movie"), ["Ann", "Bob"]);
  assert.deepEqual(await names("series"), ["Sid", "Ann"]);
  assert.deepEqual((await names("all")).sort(), ["Ann", "Bob", "Sid"]);
  const ann = (await browsePeople("all", 0, 10, undefined, "all"))!.people.find((p) => p.name === "Ann")!;
  assert.equal(ann.movies, 4);
  assert.equal(ann.shows, 1);
});
