// What the rehearsals of both real programs share (lists.test.mjs, titles.test.mjs): a stand-in portal, and a new install
// with a folder of its own whose server is started, asked and stopped.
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
import { after } from "node:test";
import zlib from "node:zlib";

const ROOT = path.resolve(import.meta.dirname, "../../..");
const BINARY = process.env.PORTALCAST_BINARY ?? path.join(process.env.CARGO_TARGET_DIR ?? path.join(ROOT, "target"), "debug/portalcast");
const NODE_ENTRY = path.join(ROOT, "dist/server.js");
const PAGE = 3;
const OF_LISTS = /get_ordered_list|get_all_program_for_ch|get_categories|get_genres|get_all_channels/;
/** When the one programme begins: the same in every run. */
const BEGINS = Math.floor(Date.now() / 3600_000) * 3600;
export const sleep = (ms) => new Promise((r) => setTimeout(r, ms));

/** Many servers run side by side here: patient, for only a fault takes so long. */
export async function until(what, get, ms = 60_000) {
  const end = Date.now() + ms;
  for (;;) {
    const got = await get();
    if (got) return got;
    if (Date.now() > end) throw new Error(`waited ${ms} ms for ${what}`);
    await sleep(50);
  }
}

// ---- outside -------------------------------------------------------------------------------------
const closers = [], folders = [], ports = new Set();
after(() => {
  for (const close of closers) close();
  for (const one of folders) fs.rmSync(one, { recursive: true, force: true });
});

/** A stand-in on this machine, closed at the end; its port. */
export async function listen(answer) {
  const server = http.createServer(answer);
  await new Promise((r) => server.listen(0, "127.0.0.1", r));
  closers.push(() => { server.closeAllConnections(); server.close(); });
  return server.address().port;
}

// ---- the portal ----------------------------------------------------------------------------------
export const film = (id, name = `Film ${id}`) => ({ id: String(id), name, cmd: `/media/${id}.mpg`, screenshot_uri: `/art/${id}.jpg`, year: "2020", added: "2026-01-01 00:00:00", is_series: 0 });
export const show = (id, name = `Show ${id}`) => ({ ...film(id, name), is_series: 1 });

/**
 * `shelves`: category id -> its titles, newest first. `slow`: ms before each page of a list. `instead(q, js)`: another
 * answer to a question about lists or the guide than `js`: `{js}` or `{status, headers, body}`. `most`: how many of
 * those questions were ever under way at once.
 */
export async function portal(name, shelves) {
  const me = { name, shelves, slow: 0, slowGuide: 0, channels: [71, 72], news: "Morning", asked: [], token: null, instead: null, busy: 0, most: 0 };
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
  me.port = await listen(async (req, res) => {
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
    const isOfLists = OF_LISTS.test(q.action);
    const other = isOfLists ? me.instead?.(q, js) : null;
    if (isOfLists) me.most = Math.max(me.most, ++me.busy);
    if (me.slow && q.action === "get_ordered_list") await sleep(me.slow);
    if (me.slowGuide && q.action === "get_all_program_for_ch") await sleep(me.slowGuide);
    if (isOfLists) me.busy--;
    if (other && !("js" in other)) return res.writeHead(other.status ?? 200, other.headers ?? {}).end(other.body ?? "");
    send(other ? other.js : js);
  });
  me.config = { providerType: "stalker", hostname: "127.0.0.1", port: me.port, https: false, contextPath: "stalker_portal", mac: `00:1A:79:00:00:0${name === "one" ? 1 : 2}`, stbType: "MAG254", groups: [], tokens: [], playCensored: true };
  me.lists = () => me.asked.filter((ask) => OF_LISTS.test(ask));
  return me;
}

// ---- the server ----------------------------------------------------------------------------------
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

/** A value of xtream_cache as text. */
export const textOf = (value) => (typeof value === "string" ? value : zlib.inflateSync(value).toString("utf8"));

/**
 * A new install with a folder of its own, its server, and what is in its database. `name`: of the folder.
 * The provider is asked by Rust, unless what `start` is given says otherwise.
 */
function newInstall(name) {
  // Its real name: the server follows links in the folders of a library.
  const folder = fs.realpathSync(fs.mkdtempSync(path.join(fs.existsSync("/dev/shm") ? "/dev/shm" : os.tmpdir(), `pc-${name}-`)));
  folders.push(folder);
  for (const one of ["public", "data"]) fs.mkdirSync(path.join(folder, one));
  fs.writeFileSync(path.join(folder, "public/index.html"), "<!doctype html>");
  fs.writeFileSync(path.join(folder, "ways-out.txt"), "");
  const logFile = path.join(folder, "server.log");
  let access = "", server = null;

  /** `more`: environment variables, which side keeps what among them. */
  async function start(more) {
    const port = await freePort();
    const env = {
      PATH: process.env.PATH, HOME: folder, TMPDIR: folder,
      PORT: String(port), SQLITE_DB_PATH: path.join(folder, "data"), PORTALCAST_PUBLIC: path.join(folder, "public"),
      PORTALCAST_NODE: process.execPath, PORTALCAST_NODE_ENTRY: NODE_ENTRY,
      PORTALCAST_PROVIDER: "rust", PORTALCAST_M3U: "rust",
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

  /** `token`: another sign-in than the first account's. */
  async function api(method, where, body, token = access) {
    const isForm = body instanceof FormData;
    const headers = { ...(token ? { authorization: `Bearer ${token}` } : {}), ...(body && !isForm ? { "content-type": "application/json" } : {}) };
    const answer = await fetch(new URL(where, server.base), { method, headers, body: isForm ? body : body && JSON.stringify(body) });
    const text = await answer.text();
    assert.ok(answer.ok, `${method} ${where}: ${answer.status} ${text.slice(0, 300)}`);
    try { return JSON.parse(text); } catch { return text; }
  }

  /** The first account: an admin, who asks from now on. Gives what it signs in with. */
  async function signUp() {
    const account = { name: "Ann", email: "ann@example.invalid", password: crypto.randomBytes(12).toString("hex") };
    access = (await api("POST", "/api/auth/setup", account)).accessToken;
    return account;
  }

  function sql(run) {
    const db = new DatabaseSync(path.join(folder, "data/database.db"));
    db.exec("PRAGMA busy_timeout = 5000");
    try { return run(db); } finally { db.close(); }
  }
  /** What the account has watched of these titles, as an app would have stored it. */
  const watched = (ids) => sql((db) => {
    const put = db.prepare("INSERT INTO user_progress (userId, profileId, mediaId, progress, completed, createdAt, updatedAt) VALUES (1, 1, ?, 50, 0, '2026-12-22 10:00:00.000 +00:00', '2026-12-22 10:00:00.000 +00:00')");
    for (const id of ids) put.run(id);
  });

  const log = () => (fs.existsSync(logFile) ? fs.readFileSync(logFile, "utf8") : "");
  const end = () => { server?.child.kill("SIGKILL"); server = null; };
  return { folder, start, stop, api, signUp, sql, watched, log, end };
}

/** `body` is given a new install; what its server logged is shown when it fails. `more`: what a rehearsal adds to it. */
export async function onNewInstall(folder, name, more, body) {
  const install = newInstall(folder);
  try {
    return await body({ ...install, ...more(install) });
  } catch (error) {
    console.error(`${name}:\n${install.log().slice(-20_000)}`);
    throw error;
  } finally {
    install.end();
  }
}
