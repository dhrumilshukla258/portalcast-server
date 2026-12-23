// The provider's lists in both real programs, on one data folder: kept by Node, then by the Rust front door
// (PORTALCAST_LISTS=rust, rust/crates/lists/src/list_side.rs), then by Node again, against a stand-in portal. The same days are
// lived once by Node alone. Then:
//   - the rows are the same: categories, channels, lists, seasons and episodes, the guide;
//   - no title is lost but the one the portal took out, and no viewer's progress;
//   - Rust asks the portal nothing that Node did not, nor more often;
// and with a slow portal: a profile switched or edited, and the server stopped, in the middle of a reading; a viewer
// who does not wait for the background; the daily comparison, with days of two seconds
// (PORTALCAST_TEST_LISTS_DAY_MS), which hides a title and ends what viewers had of it only a week later; a title that
// goes and comes back; a portal that gives half an answer, a wrong one or none, and one that asks for a pause; and
// lists that Node takes back when they have run out. The three days and a change of the profile are also gone through with
// Admin's pages in Node (`RUST_LEAVE`), which then asks for the lists it wants changed.
//
// Run: node --test rust/tests/both/lists.test.mjs   (after `cargo build` and `npm run build`)
import assert from "node:assert/strict";
import { describe, test } from "node:test";
import zlib from "node:zlib";
import { film, onNewInstall, portal, show, sleep, textOf, until } from "./install.mjs";

const SPAN = 2 ** 48; // src/providers/profileIds.ts
/** Admin's pages, the profiles among them, and the downloads are Node's. */
const ADMIN_IN_NODE = { RUST_LEAVE: "settings,users,content,downloads,profiles" };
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
/** `sides`: who keeps the lists on each of three days. `more`: of the environment. Gives the rows after each, and what was asked on it. */
async function threeDays({ start: startWith, stop, setUp, api, watched, rows, idsOf, listOf, log }, sides, more) {
  const start = (side) => startWith(side, more);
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

/** The same days in four installs at once: by Node alone, handed to Rust and back, so with Admin in Node, by Rust alone. */
async function sameDays() {
  const lived = (name, sides, more = {}) => onNewInstall("lists", `three days: ${name}`, withLists, (install) => threeDays(install, sides, more));
  const [alone, both, inNode, rust] = await Promise.all([
    lived("Node", ["node", "node", "node"]), lived("Node, Rust, Node", ["node", "rust", "node"]),
    lived("Node, Rust, Node, with Admin in Node", ["node", "rust", "node"], ADMIN_IN_NODE), lived("Rust", ["rust", "rust", "rust"]),
  ]);
  for (const [i, day] of both.days.entries()) assert.deepEqual(day.rows, alone.days[i].rows, `day ${i + 1}: Node, Rust, Node`);
  for (const [i, day] of inNode.days.entries()) assert.deepEqual(day.rows, alone.days[i].rows, `day ${i + 1}: Node, Rust, Node, with Admin in Node`);
  assert.deepEqual(rust.days[0].rows, alone.days[0].rows, "a first fill by Rust");
  const { lists, progress } = both.days[2].rows;
  const ids = (key) => lists[key].map((item) => item.stream_id ?? item.series_id).sort();
  assert.deepEqual(ids("vod_streams_12"), [501, 502, 503, 504, 505, 506, 507]);
  assert.deepEqual(ids("vod_streams_13"), [511, 513, 514]);
  assert.deepEqual(progress.map((row) => row.mediaId), ["movie_501", "movie_512", "series_601"], "what viewers have stays");

  const count = (asked) => asked.reduce((n, ask) => n.set(ask, (n.get(ask) ?? 0) + 1), new Map());
  const usual = count(alone.days[1].asked);
  for (const one of [both, inNode]) {
    for (const [ask, n] of count(one.days[1].asked)) assert.ok(n <= (usual.get(ask) ?? 0), `asked ${n} times, by Node ${usual.get(ask) ?? 0}: ${ask}`);
    const kept = one.log.split("\n").filter((line) => line.includes("lists_kept_by")).map((line) => /"side":"(\w+)"/.exec(line)?.[1]);
    assert.deepEqual(kept, ["node", "rust", "node"]);
    assert.ok(!one.log.includes("not written here, the front door keeps them"), "nothing in Node tried to write them");
  }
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

/** Two categories of 60 films in lists of Rust's, their guide, and which hold no series; what is stored then. */
async function filled({ start, stop, setUp, api, idsOf, listOf, rows }, p) {
  await start("rust", ADMIN_IN_NODE);
  const [id] = await setUp(p);
  await api("POST", `/api/profiles/${id}/activate`);
  for (const what of ["groups", "channels", "movie-groups"]) await api("GET", `/api/v2/refresh-${what}`);
  await until("the films", () => idsOf("vod_streams_12").length === 60 && idsOf("vod_streams_13").length === 60);
  await api("POST", "/api/v2/refresh-epg");
  await until("the guide", () => JSON.stringify(rows().guides).includes("Morning of one"));
  await stop();
  await start("rust", ADMIN_IN_NODE);
  await until("the look for series", () => listOf("series_list_12") && listOf("series_list_13"));
  await stop();
  return rows();
}

const eventsIn = (log, name) => log().split(`"event":"${name}"`).length - 1;
const sixty = () => portal("one", { 12: many(1000, 60), 13: many(2000, 60) });

scenarios["half an answer, a wrong one or none takes nothing away"] = async (install) => {
  const { start, stop, api, sql, watched, rows, idsOf, log } = install;
  const p = await sixty();
  const stored = await filled(install, p);
  watched(["movie_1059"]);
  stored.progress = rows().progress;
  const isList = (q) => q.action === "get_ordered_list";
  const answers = {
    nothing: (q) => ({ js: isList(q) ? { total_items: 0, max_page_items: 3, data: [] } : q.action === "get_all_channels" ? { data: [] } : [] }),
    "a few, said to be all": (q, js) => (isList(q) ? { js: { ...js, total_items: 3, data: Number(q.p || 1) === 1 ? js.data : [] } } : null),
    "one title less, and a page that is empty": (q, js) => (isList(q) ? { js: { ...js, total_items: 59, data: Number(q.p || 1) === 2 ? [] : js.data } } : null),
    "an error": () => ({ status: 500 }),
    // Last: it can end the session, and signing in anew then waits.
    "a page of something else": () => ({ headers: { "content-type": "text/html" }, body: "<html>busy</html>" }),
  };
  for (const [what, instead] of Object.entries(answers)) {
    p.instead = instead;
    // As after a day off: the lists have run out, too.
    sql((db) => db.exec("UPDATE xtream_cache SET expiresAt = '2020-01-01 00:00:00.000 +00:00'"));
    const count = () => eventsIn(log, "lists_compared");
    const compared = count();
    await start("rust", { ...ADMIN_IN_NODE, PORTALCAST_TEST_LISTS_DAY_MS: "2000" });
    const page = await api("GET", "/api/v2/movies?category=12&page=1");
    assert.ok(page.data.length > 0, `${what}: a viewer sees the films`);
    for (const where of ["refresh-groups", "refresh-channels", "refresh-movie-groups"]) await api("GET", `/api/v2/${where}`).catch(() => {});
    const guides = () => eventsIn(log, "guide_refreshed") + eventsIn(log, "guide_not_refreshed");
    const refreshed = guides();
    await api("POST", "/api/v2/refresh-epg");
    await until(`${what}: a comparison and a guide`, () => count() > compared && guides() > refreshed);
    await stop();
    assert.deepEqual(rows(), stored, what);
    assert.equal(sql((db) => db.prepare("SELECT value FROM system_config WHERE key = 'hidden_titles'").get()), undefined, `${what}: nothing is hidden`);
    if (what === "a few, said to be all") {
      // The doubt is noted, and Node, which has the lists back, holds on to them too.
      assert.ok(sql((db) => db.prepare("SELECT value FROM system_config WHERE key = 'content_sweep_doubts'").get()));
      const ended = () => log().split("[Catchup] Scan complete").length;
      const before = ended();
      await start("node", ADMIN_IN_NODE);
      await api("POST", "/api/v2/catchup-scan");
      await until("Node's comparison", () => ended() > before);
      await stop();
      assert.deepEqual(rows().lists, stored.lists, "Node after a doubt of Rust's");
    }
    if (what === "an error") {
      // It is itself again: what is new comes, and nothing else changes.
      p.instead = null;
      p.shelves = { ...p.shelves, 13: [film(2999), ...p.shelves[13]] };
      await start("rust", ADMIN_IN_NODE);
      await until("the new film", () => idsOf("vod_streams_13").includes(2999));
      await stop();
      assert.equal(idsOf("vod_streams_13").length, 61);
      stored.lists = rows().lists;
    }
  }
};

scenarios["a portal that asks for a pause gets it, and one question at a time"] = async (install) => {
  const { start, stop, api, idsOf, rows } = install;
  const p = await sixty();
  p.channels = [71, 72, 73, 74, 75];
  await filled(install, p);
  p.shelves = { ...p.shelves, 13: [film(2999), ...p.shelves[13]] };
  p.news = "Evening";
  const at = [];
  p.instead = () => {
    at.push(Date.now());
    return at.length === 1 ? { status: 429, headers: { "retry-after": "2" } } : null;
  };
  [p.slow, p.slowGuide, p.most] = [50, 50, 0];
  await start("rust", ADMIN_IN_NODE);
  // Everything at once: the day's lists, the guide, and what an admin starts by hand.
  for (const what of ["refresh-epg", "catchup-scan", "warm-xtream-vod"]) await api("POST", `/api/v2/${what}`);
  await until("the new film and guide", () => idsOf("vod_streams_13").includes(2999) && JSON.stringify(rows().guides).includes("Evening of one"), 90_000);
  await stop();
  assert.ok(at[1] - at[0] >= 1900, `${at[1] - at[0]} ms after "too many requests"`);
  assert.equal(p.most, 1, "never two questions at once");
  assert.equal(idsOf("vod_streams_12").length, 60);
};

for (const how of ["the comparison", "an open"]) {
  scenarios[`a title that goes by ${how} comes back with all that viewers have of it, and Node takes the lists back`] = async ({ start, stop, setUp, api, sql, watched, idsOf, rows, log }) => {
    const p = await portal("one", { 12: many(501, 4), 13: many(511, 3) });
    const all = (text) => sql((db) => db.prepare(text).all().map((row) => ({ ...row })));
    const titles = () => all("SELECT id FROM content_meta ORDER BY id").map((row) => row.id);
    const config = (key) => { const row = all(`SELECT value FROM system_config WHERE key = '${key}'`)[0]; return row && JSON.parse(row.value); };
    await start("rust", ADMIN_IN_NODE);
    const [id] = await setUp(p);
    await api("POST", `/api/profiles/${id}/activate`);
    await api("GET", "/api/v2/refresh-movie-groups");
    await until("the films", () => idsOf("vod_streams_12").length === 4 && idsOf("vod_streams_13").length === 3);
    await stop();
    // The day ends with their rows.
    await start("rust", ADMIN_IN_NODE);
    await until("their rows", () => titles().length === 7);
    await api("PUT", "/api/user/list/movie_512");
    await stop();
    watched(["movie_501", "movie_512"]);

    const whole = p.shelves[13];
    p.shelves = { ...p.shelves, 13: whole.filter((one) => one.id !== "512") };
    await start("rust", { ...ADMIN_IN_NODE, ...(how === "an open" ? {} : { PORTALCAST_TEST_LISTS_DAY_MS: "2000" }) });
    if (how === "an open") await api("GET", "/api/v2/movies?movieId=512&category=13&page=1").catch(() => {});
    await until("its end", () => !idsOf("vod_streams_13").includes(512) && !titles().includes("movie_512"));
    assert.ok(config("hidden_titles").movie_512, "noted: a viewer has something of it");
    await stop();

    p.shelves = { ...p.shelves, 13: whole };
    // Nothing brings a title back within ten minutes of the comparison that hid it: as if they had passed.
    sql((db) => db.prepare("UPDATE system_config SET value = ? WHERE key = 'hidden_at:movie_512'").run(String(Date.now() - 60_000)));
    // A page of the portal's is kept for ten minutes, five of these days: a start asks it anew.
    await start("rust", { ...ADMIN_IN_NODE, PORTALCAST_TEST_LISTS_DAY_MS: "2000" });
    await until("its return", () => idsOf("vod_streams_13").includes(512) && titles().includes("movie_512"));
    await until("the note to go", () => !config("hidden_titles")?.movie_512);
    const isThere = () => {
      assert.deepEqual(all("SELECT mediaId, progress FROM user_progress ORDER BY mediaId"), [{ mediaId: "movie_501", progress: 50 }, { mediaId: "movie_512", progress: 50 }]);
      assert.deepEqual(all("SELECT contentId FROM user_list"), [{ contentId: "movie_512" }]);
      assert.equal(titles().length, 7);
    };
    await stop();
    isThere();

    // Node again, when all of Rust's lists have run out: it reads them, and asks for what is new alone.
    const { lists, genres } = rows();
    sql((db) => db.exec("UPDATE xtream_cache SET expiresAt = '2020-01-01 00:00:00.000 +00:00'"));
    p.asked = [];
    await start("node", ADMIN_IN_NODE);
    const pages = () => p.lists().filter((ask) => ask.includes("get_ordered_list"));
    await until("Node's look for new films", () => ["12", "13"].every((category) => pages().some((ask) => ask.includes(`["category","${category}"]`))));
    await sleep(1500);
    assert.equal(pages().length, 2, `one page of each category: ${pages().join(" ")}`);
    await stop();
    assert.deepEqual({ lists: rows().lists, genres: rows().genres }, { lists, genres });
    isThere();
    assert.ok(!log().includes("not written here, the front door keeps them"));
  };
}

scenarios["not without both ways to a provider"] = async ({ start, stop, log }) => {
  await start("rust", { PORTALCAST_M3U: "node" });
  await stop();
  const line = log().split("\n").find((text) => text.includes("lists_kept_by"));
  assert.equal(JSON.parse(line).side, "node");
  assert.match(JSON.parse(line).why, /PORTALCAST_M3U/);
};

// The same with Admin's pages in Node: it changes the profile, and asks for the lists to be forgotten.
for (const name of ["a profile switched in the middle of a reading", "a profile edited in the middle of a guide, and another one deleted"]) {
  const body = scenarios[name];
  scenarios[`${name}, by Node`] = (install) => body({ ...install, start: (lists, more = {}) => install.start(lists, { ...ADMIN_IN_NODE, ...more }) });
}

// Each has its own folder, ports and portals, so they all run at once.
describe("the provider's lists", { concurrency: 8 }, () => {
  test("three days: whoever keeps the lists, the rows are Node's", { timeout: 240_000 }, sameDays);
  for (const [name, body] of Object.entries(scenarios)) test(name, { timeout: 240_000 }, () => onNewInstall("lists", name, withLists, body));
});
