// The provider's lists in both real programs, on one data folder: kept by Node, then by the Rust front door
// (PORTALCAST_LISTS=rust, rust/crates/lists/src/list_side.rs), then by Node again, against a stand-in portal. The same days are
// lived once by Node alone. Then:
//   - the rows are the same: categories, channels, lists, seasons and episodes, the guide;
//   - no title is lost but the one the portal took out, and no viewer's progress;
//   - Rust asks the portal nothing that Node did not, nor more often;
// and with a slow portal: a profile switched or edited, and the server stopped, in the middle of a reading; a viewer
// who does not wait for the background; and the daily comparison, with days of two seconds
// (PORTALCAST_TEST_LISTS_DAY_MS), which hides a title and ends what viewers had of it only a week later.
//
// Run: node --test rust/tests/both/lists.test.mjs   (after `cargo build` and `npm run build`)
import assert from "node:assert/strict";
import { describe, test } from "node:test";
import zlib from "node:zlib";
import { film, onNewInstall, portal, show, sleep, textOf, until } from "./install.mjs";

const SPAN = 2 ** 48; // src/providers/profileIds.ts
/** What this rehearsal adds to an install. */
function withLists({ start: startWith, api, signUp, sql }) {
  /** `lists`: which side keeps them. */
  const start = (lists, more = {}) => startWith({ PORTALCAST_LISTS: lists, ...more });

  async function setUp(...all) {
    await signUp();
    // The first one is the profile a new install has, active and with the portal's own ids; each other one's ids are
    // moved into a range of their own when it is first activated.
    const [first, ...others] = all;
    await api("PUT", "/api/profiles/1", { name: first.name, config: first.config });
    const ids = [1];
    for (const p of others) ids.push((await api("POST", "/api/profiles", { name: p.name, config: p.config })).id);
    return ids;
  }

  const listOf = (key) => {
    const row = sql((db) => db.prepare("SELECT value FROM xtream_cache WHERE key = ?").get(key));
    return row ? JSON.parse(textOf(row.value)) : null;
  };
  const idsOf = (key) => (listOf(key) ?? []).map((item) => item.stream_id ?? item.series_id);

  /** Everything the lists are, without the times and row numbers that differ between two runs. */
  function rows() {
    return sql((db) => {
      const all = (text) => db.prepare(text).all().map((row) => ({ ...row }));
      const guides = all("SELECT profileId, data FROM epg_cache WHERE profileId IS NOT NULL ORDER BY profileId");
      return {
        genres: all("SELECT id, title, number, alias, censored, type, profileId FROM genres ORDER BY id"),
        channels: all("SELECT id, name, cmd, logo, tv_genre_id, censored, number, profileId FROM channels ORDER BY id"),
        episodes: all("SELECT * FROM episode_index ORDER BY episodeId"),
        lists: Object.fromEntries(all("SELECT key, value FROM xtream_cache WHERE key GLOB 'vod_streams_*' OR key GLOB 'series_*' OR key GLOB 'portal_series_source*' ORDER BY key").map((row) => [row.key, JSON.parse(textOf(row.value))])),
        guides: guides.map(({ profileId, data }) => [profileId, JSON.parse(zlib.gunzipSync(Buffer.from(data, "base64")).toString("utf8"))]),
        progress: all("SELECT userId, mediaId, progress FROM user_progress ORDER BY mediaId"),
      };
    });
  }

  return { start, setUp, listOf, idsOf, rows };
}

// ---- three days ----------------------------------------------------------------------------------
/** `sides`: who keeps the lists on each of three days. Gives the rows after each, and what was asked on it. */
async function threeDays({ start, stop, setUp, api, watched, rows, idsOf, listOf, log }, sides) {
  const p = await portal("one", { 12: [film(505), show(601), film(504), film(503), film(502), film(501)], 13: [film(513), film(512), film(511)], 14: [show(602)] });
  const days = [];
  const guideSays = (text) => until(`the guide "${text}"`, () => JSON.stringify(rows().guides).includes(text));
  const isRead = (id) => until(`the episodes of ${id}`, () => listOf(`series_info_${id}`)?.episodes?.["1"]?.length === 2);
  const endDay = async () => {
    await stop();
    // The portal has another port in every run, and pictures have it in their address.
    days.push({ rows: JSON.parse(JSON.stringify(rows()).replaceAll(`127.0.0.1:${p.port}`, "portal")), asked: p.lists() });
    p.asked = [];
  };

  // A first fill.
  await start(sides[0]);
  const [id] = await setUp(p);
  await api("POST", `/api/profiles/${id}/activate`);
  await api("GET", "/api/v2/refresh-groups");
  await api("GET", "/api/v2/refresh-channels");
  await api("GET", "/api/v2/refresh-movie-groups");
  await until("the first films", () => idsOf("vod_streams_12").length === 5 && idsOf("vod_streams_13").length === 3 && idsOf("series_list_14").length === 1);
  await api("POST", "/api/v2/warm-xtream-series");
  await isRead(601);
  await isRead(602);
  await api("POST", "/api/v2/refresh-epg");
  await guideSays("Morning of one");
  await endDay();
  watched(["movie_501", "movie_512", "series_601"]);

  // New titles, one taken out, another guide.
  p.shelves = { ...p.shelves, 12: [film(507), show(603), film(506), ...p.shelves[12]], 13: [film(513), film(511)] };
  p.news = "Evening";
  await start(sides[1]);
  await until("the new films", () => idsOf("vod_streams_12").includes(506) && idsOf("series_list_12").includes(603));
  await isRead(603);
  await api("POST", "/api/v2/catchup-scan");
  await until("the one that is gone", () => !idsOf("vod_streams_13").includes(512));
  await api("POST", "/api/v2/refresh-epg");
  await guideSays("Evening of one");
  await until("an app to see the new film", async () => (await api("GET", "/api/v2/movies?category=12&page=1")).data.some((item) => String(item.id) === "507"));
  await endDay();

  // One more, by whoever keeps them now.
  p.shelves = { ...p.shelves, 13: [film(514), ...p.shelves[13]] };
  await start(sides[2]);
  await until("the last new film", () => idsOf("vod_streams_13").includes(514));
  await api("POST", "/api/v2/cleanup-genres");
  await endDay();
  return { days, log: log() };
}

/** The same days in three installs at once: by Node alone, handed to Rust and back, by Rust alone. */
async function sameDays() {
  const lived = (name, sides) => onNewInstall("lists", `three days: ${name}`, withLists, (install) => threeDays(install, sides));
  const [alone, both, rust] = await Promise.all([
    lived("Node", ["node", "node", "node"]), lived("Node, Rust, Node", ["node", "rust", "node"]), lived("Rust", ["rust", "rust", "rust"]),
  ]);
  for (const [i, day] of both.days.entries()) assert.deepEqual(day.rows, alone.days[i].rows, `day ${i + 1}: Node, Rust, Node`);
  assert.deepEqual(rust.days[0].rows, alone.days[0].rows, "a first fill by Rust");
  const { lists, progress } = both.days[2].rows;
  const ids = (key) => lists[key].map((item) => item.stream_id ?? item.series_id).sort();
  assert.deepEqual(ids("vod_streams_12"), [501, 502, 503, 504, 505, 506, 507]);
  assert.deepEqual(ids("vod_streams_13"), [511, 513, 514]);
  assert.deepEqual(progress.map((row) => row.mediaId), ["movie_501", "movie_512", "series_601"], "what viewers have stays");

  const count = (asked) => asked.reduce((n, ask) => n.set(ask, (n.get(ask) ?? 0) + 1), new Map());
  const usual = count(alone.days[1].asked);
  for (const [ask, n] of count(both.days[1].asked)) assert.ok(n <= (usual.get(ask) ?? 0), `asked ${n} times, by Node ${usual.get(ask) ?? 0}: ${ask}`);
  const kept = both.log.split("\n").filter((line) => line.includes("lists_kept_by")).map((line) => /"side":"(\w+)"/.exec(line)?.[1]);
  assert.deepEqual(kept, ["node", "rust", "node"]);
  assert.ok(!both.log.includes("not written here, the front door keeps them"), "nothing in Node tried to write them");
}

// ---- in the middle -------------------------------------------------------------------------------
const many = (from, n) => Array.from({ length: n }, (_, i) => film(from + i));

const scenarios = {};

scenarios["a profile switched in the middle of a reading"] = async ({ start, stop, setUp, api, rows, idsOf }) => {
  const one = await portal("one", { 12: many(1000, 60), 13: many(2000, 60) });
  const two = await portal("two", { 12: many(3000, 7) });
  await start("rust");
  const ids = await setUp(one, two);
  await api("POST", `/api/profiles/${ids[0]}/activate`);
  one.slow = 100;
  await api("GET", "/api/v2/refresh-movie-groups");
  await until("some pages", () => one.lists().length > 4);
  await api("POST", `/api/profiles/${ids[1]}/activate`);
  await sleep(300);
  const before = one.asked.length;
  await api("GET", "/api/v2/refresh-movie-groups");
  await until("the films of two", () => idsOf(`vod_streams_${SPAN + 12}`).length === 7);
  await sleep(500);
  assert.equal(one.asked.length, before, "the old portal hears nothing more");
  assert.deepEqual(idsOf(`vod_streams_${SPAN + 12}`), many(3000, 7).map((item) => SPAN + Number(item.id)));
  const { lists } = rows();
  const ofOne = Object.keys(lists).filter((key) => /^vod_streams_1\d$/.test(key));
  for (const key of ofOne) assert.equal(lists[key].length, 60, `${key} is whole or not there`);
  // Back: what was broken off is read from the start.
  one.slow = 0;
  await api("POST", `/api/profiles/${ids[0]}/activate`);
  await api("GET", "/api/v2/refresh-movie-groups");
  await until("the films of one", () => idsOf("vod_streams_12").length === 60 && idsOf("vod_streams_13").length === 60);
  assert.ok((await stop()) < 8000);
};

scenarios["the server stopped in the middle of a reading"] = async ({ start, stop, setUp, api, sql, rows, idsOf }) => {
  const p = await portal("one", { 12: many(1000, 60), 13: many(2000, 60) });
  await start("rust");
  const [id] = await setUp(p);
  await api("POST", `/api/profiles/${id}/activate`);
  p.slow = 100;
  await api("GET", "/api/v2/refresh-movie-groups");
  await until("some pages", () => p.lists().length > 4);
  assert.ok((await stop()) < 8000);
  const { lists } = rows();
  for (const [key, list] of Object.entries(lists)) if (key.startsWith("vod_streams_")) assert.equal(list.length, 60, `${key} is whole or not there`);
  assert.equal(sql((db) => db.prepare("PRAGMA integrity_check").get().integrity_check), "ok");
  p.slow = 0;
  // Whoever comes next fills them.
  await start("node");
  await until("all films", () => idsOf("vod_streams_12").length === 60 && idsOf("vod_streams_13").length === 60);
  await stop();
};

scenarios["a profile edited in the middle of a guide, and another one deleted"] = async ({ start, stop, setUp, api, sql, rows }) => {
  const one = await portal("one", { 12: many(1000, 3) });
  const two = await portal("two", { 12: many(3000, 3) });
  one.channels = Array.from({ length: 40 }, (_, i) => 100 + i);
  one.slowGuide = 100;
  await start("rust");
  const [edited, other] = await setUp(one, two);
  const channelsOf = (id) => sql((db) => db.prepare("SELECT COUNT(*) AS n FROM channels WHERE profileId = ?").get(id).n);
  const fetchAll = async () => {
    await api("GET", "/api/v2/refresh-groups");
    await api("GET", "/api/v2/refresh-channels");
  };
  await api("POST", `/api/profiles/${other}/activate`);
  await fetchAll();
  assert.equal(channelsOf(other), 2);
  await api("POST", `/api/profiles/${edited}/activate`);
  await fetchAll();
  await api("POST", "/api/v2/refresh-epg");
  const asked = () => one.asked.filter((ask) => ask.includes("get_all_program_for_ch")).length;
  await until("half the guide", () => asked() > 10);
  // The same profile at another portal.
  await api("PUT", `/api/profiles/${edited}`, { config: { ...one.config, port: two.port, mac: "00:1A:79:00:00:03" } });
  const before = asked();
  assert.deepEqual(rows().guides, [], "nothing of the old portal");
  await fetchAll();
  await until("the new portal's guide", async () => {
    await api("POST", "/api/v2/refresh-epg");
    await sleep(500);
    return JSON.stringify(rows().guides).includes("Morning of two");
  });
  assert.ok(!JSON.stringify(rows().guides).includes("Morning of one"));
  assert.ok(asked() <= before + 1, "the old portal hears nothing more");
  // One that is not active goes with what is stored of it, and nothing else does.
  await api("DELETE", `/api/profiles/${other}`);
  assert.equal(channelsOf(other), 0);
  assert.equal(channelsOf(edited), 2);
  await stop();
};

scenarios["a viewer goes before the background"] = async ({ start, stop, setUp, api, listOf }) => {
  const p = await portal("one", { 12: many(1000, 60), 13: many(2000, 6) });
  await start("rust", { PORTAL_BACKGROUND_GAP_MS: "500" });
  const [id] = await setUp(p);
  await api("POST", `/api/profiles/${id}/activate`);
  await api("GET", "/api/v2/refresh-movie-groups");
  await until("the warm-up", () => p.lists().some((ask) => ask.includes("get_ordered_list")));
  // Twenty pages and half a second before each: the first category takes ten seconds.
  const began = Date.now();
  const page = await api("GET", "/api/v2/movies?category=13&page=1");
  assert.ok(page.data.some((item) => String(item.id) === "2000"));
  assert.ok(Date.now() - began < 4000, `${Date.now() - began} ms`);
  assert.equal(listOf("vod_streams_12"), null, "the warm-up is still at the first one");
  await stop();
};

scenarios["the daily comparison: a title goes, and what viewers have of it a week later"] = async ({ start, stop, setUp, api, sql, watched, idsOf }) => {
  const p = await portal("one", { 12: many(501, 4), 13: many(511, 3) });
  await start("rust");
  const [id] = await setUp(p);
  await api("POST", `/api/profiles/${id}/activate`);
  await api("GET", "/api/v2/refresh-movie-groups");
  await until("the films", () => idsOf("vod_streams_12").length === 4 && idsOf("vod_streams_13").length === 3);
  await stop();
  watched(["movie_501", "movie_512"]);
  const progress = () => sql((db) => db.prepare("SELECT mediaId FROM user_progress ORDER BY mediaId").all().map((row) => row.mediaId));
  const hidden = () => JSON.parse(sql((db) => db.prepare("SELECT value FROM system_config WHERE key = 'hidden_titles'").get())?.value ?? "{}");

  p.shelves = { ...p.shelves, 13: [film(511), film(513)] };
  // The first day compares nothing; the days after it do.
  await start("rust", { PORTALCAST_TEST_LISTS_DAY_MS: "2000" });
  await until("the comparison", () => !idsOf("vod_streams_13").includes(512), 60_000);
  assert.deepEqual(idsOf("vod_streams_13"), [511, 513]);
  await until("its note", () => hidden().movie_512);
  assert.equal(hidden().movie_512.category, "13");
  await sleep(4500);
  assert.deepEqual(progress(), ["movie_501", "movie_512"], "a day later viewers still have it");
  // As if it had been hidden eight days ago; the provider is asked once more, and has none.
  const old = hidden();
  old.movie_512.at -= 8 * 86_400_000;
  sql((db) => db.prepare("UPDATE system_config SET value = ? WHERE key = 'hidden_titles'").run(JSON.stringify(old)));
  await until("its end", () => !progress().includes("movie_512"), 60_000);
  assert.deepEqual(progress(), ["movie_501"]);
  // The note goes last: a stop before that, and the next day ends it again.
  await until("the end of its note", () => !hidden().movie_512);
  assert.deepEqual(hidden(), {});
  assert.deepEqual(idsOf("vod_streams_12"), [501, 502, 503, 504]);
  await stop();
};

scenarios["not without both ways to a provider"] = async ({ start, stop, log }) => {
  await start("rust", { PORTALCAST_M3U: "node" });
  await stop();
  const line = log().split("\n").find((text) => text.includes("lists_kept_by"));
  assert.equal(JSON.parse(line).side, "node");
  assert.match(JSON.parse(line).why, /PORTALCAST_M3U/);
};

// Each has its own folder, ports and portals, so they all run at once.
describe("the provider's lists", { concurrency: 8 }, () => {
  test("three days: whoever keeps the lists, the rows are Node's", { timeout: 240_000 }, sameDays);
  for (const [name, body] of Object.entries(scenarios)) test(name, { timeout: 240_000 }, () => onNewInstall("lists", name, withLists, body));
});
