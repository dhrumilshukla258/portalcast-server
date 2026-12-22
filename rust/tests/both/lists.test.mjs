// The provider's lists in both real programs, on one data folder: kept by Node, then by the Rust front door
// (PORTALCAST_LISTS=rust, rust/src/list_side.rs), then by Node again, against a stand-in portal. The same days are
// lived once by Node alone. Then:
//   - the rows are the same: categories, channels, lists, seasons and episodes, the guide;
//   - no title is lost but the one the portal took out, and no viewer's progress;
//   - Rust asks the portal nothing that Node did not, nor more often;
// and with a slow portal: a profile switched or edited, and the server stopped, in the middle of a reading; a viewer
// who does not wait for the background; and the daily comparison, with days of two seconds
// (PORTALCAST_TEST_LISTS_DAY_MS), which hides a title and ends what viewers had of it only a week later.
//
// Run: node --test rust/tests/both/lists.test.mjs   (after `cargo build` and `npm run build`)
// PORTALCAST_BINARY: another program than the one cargo built.
import assert from "node:assert/strict";
import { spawn } from "node:child_process";
import crypto from "node:crypto";
import fs from "node:fs";
import http from "node:http";
import net from "node:net";
import os from "node:os";
import path from "node:path";
import { DatabaseSync } from "node:sqlite";
import { after, describe, test } from "node:test";
import zlib from "node:zlib";

const ROOT = path.resolve(import.meta.dirname, "../../..");
const BINARY = process.env.PORTALCAST_BINARY ?? path.join(process.env.CARGO_TARGET_DIR ?? path.join(ROOT, "target"), "debug/portalcast");
const NODE_ENTRY = path.join(ROOT, "dist/server.js");
const PAGE = 3;
/** When the one programme begins: the same in every run. */
const BEGINS = Math.floor(Date.now() / 3600_000) * 3600;
const SPAN = 2 ** 48; // src/providers/profileIds.ts
const sleep = (ms) => new Promise((r) => setTimeout(r, ms));

/** Many servers run side by side here: patient, for only a fault takes so long. */
async function until(what, get, ms = 60_000) {
  const end = Date.now() + ms;
  for (;;) {
    const got = await get();
    if (got) return got;
    if (Date.now() > end) throw new Error(`waited ${ms} ms for ${what}`);
    await sleep(50);
  }
}

// ---- the portal ----------------------------------------------------------------------------------
const film = (id) => ({ id: String(id), name: `Film ${id}`, cmd: `/media/${id}.mpg`, screenshot_uri: `/art/${id}.jpg`, year: "2020", added: "2026-01-01 00:00:00", is_series: 0 });
const show = (id) => ({ ...film(id), name: `Show ${id}`, is_series: 1 });

/** `shelves`: category id -> its titles, newest first. `slow`: ms before each page of a list. */
async function portal(name, shelves) {
  const me = { name, shelves, slow: 0, slowGuide: 0, channels: [71, 72], news: "Morning", asked: [], token: null };
  const page = (all, p) => ({ total_items: all.length, max_page_items: PAGE, data: all.slice((p - 1) * PAGE, p * PAGE) });
  /** A show has one season of two episodes. */
  const parts = (id, season) => (season
    ? [1, 2].map((n) => ({ id: String(id * 100 + n), name: `Part ${n}`, is_episode: true, series_number: n, date_add: "2026-01-02" }))
    : [{ id: String(id * 10 + 1), is_season: true, season_number: 1, season_name: "Season 1", season_series: 2, date_add: "2026-01-01" }]);
  const answers = {
    get_profile: () => ({ id: "7", status: 1, blocked: "0", expire_billing_date: "January 1, 2030" }),
    get_genres: () => [{ id: "1", title: "News", censored: 0 }],
    get_all_channels: () => ({ data: me.channels.map((id, i) => ({ id: String(id), name: `Channel ${id} of ${name}`, number: String(i + 1), cmd: `ffrt http://localhost/ch/${id}`, logo: "", tv_genre_id: "1", censored: 0 })) }),
    get_categories: (q) => (q.type === "vod" ? Object.keys(me.shelves).map((id) => ({ id, title: `Category ${id}`, censored: 0 })) : []),
    get_ordered_list: (q) => {
      const p = Number(q.p || 1), id = Number(q.movie_id || 0);
      if (q.type !== "vod") return page([], p);
      if (!id) return page(me.shelves[q.category] ?? [], p);
      const title = Object.values(me.shelves).flat().find((one) => Number(one.id) === id);
      return page(title?.is_series ? parts(id, Number(q.season_id || 0)) : title ? [title] : [], p);
    },
    get_epg_info: () => null,
    get_all_program_for_ch: (q) => (q.ch_id === "72" ? [] : [{ id: "1", ch_id: q.ch_id, name: `${me.news} of ${name}`, start_timestamp: String(BEGINS), stop_timestamp: String(BEGINS + 7200) }]),
    create_link: () => ({ id: "1", cmd: "ffmpeg http://127.0.0.1:1/none" }),
  };
  const server = http.createServer(async (req, res) => {
    const q = Object.fromEntries(new URL(req.url, "http://portal").searchParams);
    if (!q.action) return res.writeHead(200).end();
    const token = String(req.headers.authorization ?? "").replace(/^Bearer ?/, "");
    const send = (js) => res.writeHead(200, { "content-type": "application/json" }).end(JSON.stringify({ js }));
    if (q.action === "handshake") {
      me.token = crypto.randomBytes(8).toString("hex");
      return send({ token: me.token, random: "r" });
    }
    if (token !== me.token) return res.writeHead(200).end("Authorization failed.");
    const { timestamp, token: _, ...what } = q;
    me.asked.push(JSON.stringify(Object.entries(what).sort(([a], [b]) => (a < b ? -1 : 1))));
    // What the answer is by the time it was asked for.
    const js = answers[q.action]?.(q) ?? null;
    if (me.slow && q.action === "get_ordered_list") await sleep(me.slow);
    if (me.slowGuide && q.action === "get_all_program_for_ch") await sleep(me.slowGuide);
    send(js);
  });
  await new Promise((r) => server.listen(0, "127.0.0.1", r));
  const { port } = server.address();
  me.port = port;
  me.config = { providerType: "stalker", hostname: "127.0.0.1", port, https: false, contextPath: "stalker_portal", mac: `00:1A:79:00:00:0${name === "one" ? 1 : 2}`, stbType: "MAG254", groups: [], tokens: [], playCensored: true };
  me.close = () => { server.closeAllConnections(); server.close(); };
  me.lists = () => me.asked.filter((ask) => /get_ordered_list|get_all_program_for_ch|get_categories|get_genres|get_all_channels/.test(ask));
  return me;
}

// ---- the server ----------------------------------------------------------------------------------
const portals = [], folders = [], ports = new Set();
after(() => {
  for (const one of portals) one.close();
  for (const one of folders) fs.rmSync(one, { recursive: true, force: true });
});

async function freePort() {
  const probe = net.createServer();
  await new Promise((r) => probe.listen(0, "127.0.0.1", r));
  const { port } = probe.address();
  await new Promise((r) => probe.close(r));
  // Another server here may have been told the same one and not be up yet.
  if (ports.has(port)) return freePort();
  ports.add(port);
  return port;
}

const textOf = (value) => (typeof value === "string" ? value : zlib.inflateSync(value).toString("utf8"));

/** A new install with a folder of its own, its server, and what is in its database. */
function newInstall() {
  const folder = fs.mkdtempSync(path.join(fs.existsSync("/dev/shm") ? "/dev/shm" : os.tmpdir(), "pc-lists-"));
  folders.push(folder);
  for (const name of ["public", "data"]) fs.mkdirSync(path.join(folder, name));
  fs.writeFileSync(path.join(folder, "public/index.html"), "<!doctype html>");
  fs.writeFileSync(path.join(folder, "ways-out.txt"), "");
  const logFile = path.join(folder, "server.log");
  let access = "", server = null;

  /** `lists`: which side keeps them; the provider is asked by Rust in any case, unless `more` says otherwise. */
  async function start(lists, more = {}) {
    const port = await freePort();
    const env = {
      PATH: process.env.PATH, HOME: folder, TMPDIR: folder,
      PORT: String(port), SQLITE_DB_PATH: path.join(folder, "data"), PORTALCAST_PUBLIC: path.join(folder, "public"),
      PORTALCAST_NODE: process.execPath, PORTALCAST_NODE_ENTRY: NODE_ENTRY,
      PORTALCAST_PROVIDER: "rust", PORTALCAST_M3U: "rust", PORTALCAST_LISTS: lists,
      NODE_OPTIONS: `--require ${path.join(import.meta.dirname, "ways-out.cjs")}`, PC_TEST_WAYS_OUT: path.join(folder, "ways-out.txt"),
      PORTAL_BACKGROUND_GAP_MS: "0", EPG_FETCH_BATCH_DELAY_MS: "0", ...more,
    };
    const log = fs.openSync(logFile, "a");
    const child = spawn(BINARY, [], { cwd: folder, env, stdio: ["ignore", log, log] });
    fs.closeSync(log);
    const ended = new Promise((r) => child.on("exit", (code) => r(code)).on("error", () => r(-1)));
    let isUp = true;
    void ended.then(() => { isUp = false; });
    server = { child, ended, base: `http://127.0.0.1:${port}` };
    await until("the server", async () => {
      if (!isUp) throw new Error("the server ended while it started");
      return fetch(`${server.base}/api/health`).then((r) => r.ok, () => false);
    }, 60_000);
  }

  async function stop() {
    const began = Date.now();
    server.child.kill("SIGTERM");
    const code = await Promise.race([server.ended, sleep(15_000).then(() => "late")]);
    assert.equal(code, 0, "it ends by itself, and well");
    server = null;
    return Date.now() - began;
  }

  async function api(method, where, body) {
    const headers = { ...(access ? { authorization: `Bearer ${access}` } : {}), ...(body ? { "content-type": "application/json" } : {}) };
    const answer = await fetch(new URL(where, server.base), { method, headers, body: body && JSON.stringify(body) });
    const text = await answer.text();
    assert.ok(answer.ok, `${method} ${where}: ${answer.status} ${text.slice(0, 300)}`);
    try { return JSON.parse(text); } catch { return text; }
  }

  async function setUp(...all) {
    const account = { name: "Ann", email: "ann@example.invalid", password: crypto.randomBytes(12).toString("hex") };
    access = (await api("POST", "/api/auth/setup", account)).accessToken;
    // The first one is the profile a new install has, active and with the portal's own ids; each other one's ids are
    // moved into a range of their own when it is first activated.
    const [first, ...others] = all;
    await api("PUT", "/api/profiles/1", { name: first.name, config: first.config });
    const ids = [1];
    for (const p of others) ids.push((await api("POST", "/api/profiles", { name: p.name, config: p.config })).id);
    return ids;
  }

  function sql(run) {
    const db = new DatabaseSync(path.join(folder, "data/database.db"));
    db.exec("PRAGMA busy_timeout = 5000");
    try { return run(db); } finally { db.close(); }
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

  const log = () => (fs.existsSync(logFile) ? fs.readFileSync(logFile, "utf8") : "");
  const end = () => { server?.child.kill("SIGKILL"); server = null; };
  return { start, stop, api, setUp, sql, listOf, idsOf, rows, log, end };
}

async function onNewInstall(name, body) {
  const install = newInstall();
  try {
    return await body(install);
  } catch (error) {
    console.error(`${name}:\n${install.log().slice(-20_000)}`);
    throw error;
  } finally {
    install.end();
  }
}

// ---- three days ----------------------------------------------------------------------------------
/** `sides`: who keeps the lists on each of three days. Gives the rows after each, and what was asked on it. */
async function threeDays({ start, stop, setUp, api, sql, rows, idsOf, listOf, log }, sides) {
  const p = await portal("one", { 12: [film(505), show(601), film(504), film(503), film(502), film(501)], 13: [film(513), film(512), film(511)], 14: [show(602)] });
  portals.push(p);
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
  sql((db) => {
    const put = db.prepare("INSERT INTO user_progress (userId, profileId, mediaId, progress, completed, createdAt, updatedAt) VALUES (1, 1, ?, 50, 0, '2026-12-22 10:00:00.000 +00:00', '2026-12-22 10:00:00.000 +00:00')");
    for (const media of ["movie_501", "movie_512", "series_601"]) put.run(media);
  });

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
  const lived = (name, sides) => onNewInstall(`three days: ${name}`, (install) => threeDays(install, sides));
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
  portals.push(one, two);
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
  portals.push(p);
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
  portals.push(one, two);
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
  portals.push(p);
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

scenarios["the daily comparison: a title goes, and what viewers have of it a week later"] = async ({ start, stop, setUp, api, sql, idsOf }) => {
  const p = await portal("one", { 12: many(501, 4), 13: many(511, 3) });
  portals.push(p);
  await start("rust");
  const [id] = await setUp(p);
  await api("POST", `/api/profiles/${id}/activate`);
  await api("GET", "/api/v2/refresh-movie-groups");
  await until("the films", () => idsOf("vod_streams_12").length === 4 && idsOf("vod_streams_13").length === 3);
  await stop();
  sql((db) => {
    const put = db.prepare("INSERT INTO user_progress (userId, profileId, mediaId, progress, completed, createdAt, updatedAt) VALUES (1, 1, ?, 50, 0, '2026-12-22 10:00:00.000 +00:00', '2026-12-22 10:00:00.000 +00:00')");
    for (const media of ["movie_501", "movie_512"]) put.run(media);
  });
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
  for (const [name, body] of Object.entries(scenarios)) test(name, { timeout: 240_000 }, () => onNewInstall(name, body));
});
