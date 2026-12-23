// The whole server as it is shipped: the Rust front door with PORTALCAST_PROVIDER=rust and the real Node
// server (dist/server.js) behind it, on a data folder of its own. Two stand-in portals on this machine
// count what reaches them. One portal account is one device, so:
//   - Node opens no connection to a portal, whatever is done;
//   - a portal sees one sign-in, over a restart too, and never a token it has replaced;
//   - after a switch the old portal hears nothing more;
//   - a playlist is downloaded once, by Rust too (PORTALCAST_M3U=rust);
//   - killed in the middle of a sign-in, it does not sign in at the next start but when the wait is over;
//   - it stops within eight seconds, even while a portal lets it wait for a sign-in.
// Then the way there and back, Node -> Rust -> Node on one data folder, with a portal that gives no token as
// long as its old session lives: whoever takes over goes on with the session there is.
//
// Run: node --test rust/tests/both/two-processes.test.mjs   (after `cargo build` and `npm run build`)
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
import { after, test } from "node:test";

const ROOT = path.resolve(import.meta.dirname, "../../..");
const BINARY = process.env.PORTALCAST_BINARY ?? path.join(process.env.CARGO_TARGET_DIR ?? path.join(ROOT, "target"), "debug/portalcast");
const NODE_ENTRY = path.join(ROOT, "dist/server.js");
const sleep = (ms) => new Promise((r) => setTimeout(r, ms));

/** Waits until `get` gives something. */
async function until(what, get, ms = 20_000) {
  const end = Date.now() + ms;
  for (;;) {
    const got = await get();
    if (got) return got;
    if (Date.now() > end) throw new Error(`waited ${ms} ms for ${what}`);
    await sleep(25);
  }
}

// ---- the portals -------------------------------------------------------------------------------
async function portal(name) {
  // `givesOne`: a handshake brings no token while there is a session, as at some real portals.
  // `refuses`: so many questions are answered as if the session were not known.
  const me = { name, asked: [], wrong: [], token: null, hangs: false, hasForgotten: false, givesOne: false, refuses: 0 };
  const at = (action) => me.asked.filter((ask) => ask.action === action).length;
  const film = { id: "501", name: `Film of ${name}`, cmd: "/media/501.mpg", category_id: "12", screenshot_uri: "", year: "2020", added: "2026-01-01 00:00:00" };
  const channel = { id: "71", name: `Channel of ${name}`, number: "1", cmd: "ffrt http://localhost/ch/71", logo: "", tv_genre_id: "1", censored: 0 };
  const now = Math.floor(Date.now() / 1000);
  // With a player's name before it, as some portals write a link.
  const link = (q) => ({ id: "1", cmd: q.type === "itv" ? `ffmpeg ${me.base}/live/71.m3u8?key=${me.asked.length}` : `ffmpeg ${me.base}/files/film.mp4?key=${me.asked.length}` });
  const answers = {
    get_profile: () => ({ id: "7", status: 1, blocked: "0", expire_billing_date: "January 1, 2030" }),
    get_genres: () => [{ id: "1", title: "News", censored: 0 }],
    get_all_channels: () => ({ data: [channel] }),
    get_categories: (q) => (q.type === "vod" ? [{ id: "12", title: "Films", censored: 0 }] : []),
    get_ordered_list: (q) => ({ total_items: q.type === "vod" ? 1 : 0, max_page_items: 14, data: q.type === "vod" && Number(q.p || 1) <= 1 && !Number(q.movie_id || 0) ? [film] : [] }),
    get_all_program_for_ch: () => [{ id: "1", ch_id: "71", name: `News of ${name}`, start_timestamp: String(now - 600), stop_timestamp: String(now + 3600) }],
    create_link: link,
  };
  const files = {
    // A link leads to the list of qualities: one that leads to the segments at once is played by neither side.
    "/live/71.m3u8": "#EXTM3U\n#EXT-X-STREAM-INF:BANDWIDTH=800000\nmedia.m3u8\n",
    "/live/media.m3u8": "#EXTM3U\n#EXT-X-TARGETDURATION:4\n#EXT-X-MEDIA-SEQUENCE:5\n#EXTINF:4,\na.ts\n#EXTINF:4,\nb.ts\n#EXTINF:4,\nc.ts\n",
    "/live/a.ts": "segment a", "/live/b.ts": "segment b", "/live/c.ts": "segment c", "/files/film.mp4": `the film of ${name}`,
  };
  const kinds = { m3u8: "application/vnd.apple.mpegurl", ts: "video/mp2t", mp4: "video/mp4" };
  const server = http.createServer((req, res) => {
    const url = new URL(req.url, "http://portal");
    const q = Object.fromEntries(url.searchParams);
    const action = q.action ?? url.pathname;
    const token = String(req.headers.authorization ?? "").replace(/^Bearer ?/, "");
    me.asked.push({ action, type: q.type, token });
    const send = (body, type = "application/json") => res.writeHead(200, { "content-type": type }).end(body);
    if (url.pathname !== "/stalker_portal/server/load.php") {
      if (files[url.pathname]) return send(files[url.pathname], kinds[url.pathname.split(".").pop()]);
      return res.writeHead(url.pathname === "/" ? 200 : 404).end();
    }
    if (me.hangs) return; // it took the question, and says nothing
    if (action === "handshake") {
      if (me.givesOne && me.token) return send(JSON.stringify({ js: {} }));
      me.token = `${name}-${at("handshake")}`;
      return send(JSON.stringify({ js: { token: me.token, random: "r" } }));
    }
    // A second session would show here: this one knows the last token only.
    if (token !== me.token) {
      if (!me.hasForgotten) me.wrong.push(`${action} with "${token}"`);
      return send("Authorization failed.", "text/html");
    }
    if (me.refuses > 0 && action !== "get_profile") {
      me.refuses--;
      return send("Authorization failed.", "text/html");
    }
    if (!answers[action]) me.wrong.push(`${action} is not known here`);
    send(JSON.stringify({ js: answers[action]?.(q) ?? null }));
  });
  await new Promise((r) => server.listen(0, "127.0.0.1", r));
  me.port = server.address().port;
  me.base = `http://127.0.0.1:${me.port}`;
  me.count = at;
  me.close = () => { server.closeAllConnections(); server.close(); };
  me.config = { providerType: "stalker", hostname: "127.0.0.1", port: me.port, https: false, contextPath: "stalker_portal", mac: `00:1A:79:00:00:0${name === "one" ? 1 : 2}`, stbType: "MAG254", groups: [], tokens: [], playCensored: true };
  return me;
}

/** A playlist's server: a channel, a film, and the guide the list names. */
async function lists() {
  const me = { name: "lists", asked: [], wrong: [] };
  const time = (ms) => new Date(ms).toISOString().replace(/[-:T]/g, "").slice(0, 14) + " +0000";
  const server = http.createServer((req, res) => {
    me.asked.push(req.url);
    if (req.url === "/list.m3u" && req.headers.authorization !== `Basic ${Buffer.from("ann:a word").toString("base64")}`) me.wrong.push("the list without the account");
    const files = {
      "/list.m3u": `#EXTM3U url-tvg="${me.base}/guide.xml"\n#EXTINF:-1 tvg-id="one" group-title="News",Channel of lists\n${me.base}/live.ts\n#EXTINF:-1 group-title="Films",Film of lists\n${me.base}/film.mp4\n`,
      "/guide.xml": `<tv><programme channel="one" start="${time(Date.now() - 600_000)}" stop="${time(Date.now() + 3600_000)}"><title>News of lists</title></programme></tv>`,
      "/film.mp4": "the film of lists",
    };
    res.writeHead(files[req.url] ? 200 : 404).end(files[req.url]);
  });
  await new Promise((r) => server.listen(0, "127.0.0.1", r));
  me.port = server.address().port;
  me.base = `http://127.0.0.1:${me.port}`;
  me.count = (url) => me.asked.filter((asked) => asked === url).length;
  me.close = () => { server.closeAllConnections(); server.close(); };
  me.config = { providerType: "m3u", m3uUrl: `http://ann:a%20word@127.0.0.1:${me.port}/list.m3u`, xmltvUrl: "", groups: [], tokens: [], playCensored: true };
  return me;
}

// ---- the server --------------------------------------------------------------------------------
const folders = [];
let folder, waysOut, logFile;
let server = null;
/** A new install. */
function newFolder() {
  folder = fs.mkdtempSync(path.join(fs.existsSync("/dev/shm") ? "/dev/shm" : os.tmpdir(), "pc-both-"));
  folders.push(folder);
  fs.mkdirSync(path.join(folder, "public"));
  fs.writeFileSync(path.join(folder, "public/index.html"), "<!doctype html>");
  fs.mkdirSync(path.join(folder, "data"));
  waysOut = path.join(folder, "ways-out.txt");
  fs.writeFileSync(waysOut, "");
  logFile = path.join(folder, "server.log");
  access = "";
}

async function freePort() {
  const probe = net.createServer();
  await new Promise((r) => probe.listen(0, "127.0.0.1", r));
  const { port } = probe.address();
  await new Promise((r) => probe.close(r));
  return port;
}

/** `asks`: which side asks the provider. */
async function start(asks = "rust") {
  const port = await freePort();
  const env = {
    PATH: process.env.PATH, HOME: folder, TMPDIR: folder,
    PORT: String(port), SQLITE_DB_PATH: path.join(folder, "data"), PORTALCAST_PUBLIC: path.join(folder, "public"),
    PORTALCAST_NODE: process.execPath, PORTALCAST_NODE_ENTRY: NODE_ENTRY, PORTALCAST_PROVIDER: asks, PORTALCAST_M3U: asks,
    NODE_OPTIONS: `--require ${path.join(import.meta.dirname, "ways-out.cjs")}`, PC_TEST_WAYS_OUT: waysOut,
    PORTAL_BACKGROUND_GAP_MS: "0", EPG_FETCH_BATCH_DELAY_MS: "0",
  };
  const log = fs.openSync(logFile, "a");
  // In the folder: no .env file of a developer's is read.
  const child = spawn(BINARY, [], { cwd: folder, env, stdio: ["ignore", log, log] });
  fs.closeSync(log);
  const ended = new Promise((r) => child.on("exit", (code, signal) => r({ code, signal })).on("error", (error) => r({ error })));
  let isUp = true;
  void ended.then(() => { isUp = false; });
  server = { child, ended, base: `http://127.0.0.1:${port}` };
  await until("the server", async () => {
    if (!isUp) throw new Error(`the server ended while it started: ${JSON.stringify(await ended)}`);
    return fetch(`${server.base}/api/health`).then((r) => r.ok, () => false);
  }, 60_000);
}

/** How long it took to end. */
async function stop() {
  const began = Date.now();
  server.child.kill("SIGTERM");
  const limit = sleep(15_000).then(() => null);
  const { code } = (await Promise.race([server.ended, limit])) ?? {};
  assert.equal(code, 0, "it ends by itself, and well");
  server = null;
  return Date.now() - began;
}

/** No time to say goodbye. Node ends when it notices. */
async function kill() {
  server.child.kill("SIGKILL");
  await server.ended;
  server = null;
  await sleep(200);
}

/** As if the wait after the last sign-in were over: `until` lies in the past (provider_profile.rs). */
function letTheWaitPass() {
  const key = crypto.createHash("sha256").update(fs.readFileSync(path.join(folder, "data/secret.key"), "utf8").trim()).digest();
  const db = new DatabaseSync(path.join(folder, "data/database.db"));
  const row = JSON.parse(db.prepare("SELECT value FROM system_config WHERE key = 'provider_sign_in'").get().value);
  const raw = Buffer.from(row.enc, "base64");
  const open = crypto.createDecipheriv("aes-256-gcm", key, raw.subarray(0, 12));
  open.setAuthTag(raw.subarray(12, 28));
  const note = JSON.parse(Buffer.concat([open.update(raw.subarray(28)), open.final()]).toString("utf8"));
  assert.ok(note.until > Date.now(), "a wait was written down before the handshake went out");
  assert.equal(note.unfinished, null);
  const iv = crypto.randomBytes(12);
  const close = crypto.createCipheriv("aes-256-gcm", key, iv);
  const closed = Buffer.concat([close.update(JSON.stringify({ ...note, until: Date.now() - 1 })), close.final()]);
  const enc = Buffer.concat([iv, close.getAuthTag(), closed]).toString("base64");
  db.prepare("UPDATE system_config SET value = ? WHERE key = 'provider_sign_in'").run(JSON.stringify({ enc }));
  db.close();
}

let access = "";
async function api(method, where, body) {
  const headers = { ...(access ? { authorization: `Bearer ${access}` } : {}), ...(body ? { "content-type": "application/json" } : {}) };
  const answer = await fetch(new URL(where, server.base), { method, headers, body: body && JSON.stringify(body) });
  const text = await answer.text();
  assert.ok(answer.ok, `${method} ${where}: ${answer.status} ${text.slice(0, 300)}`);
  try { return JSON.parse(text); } catch { return text; }
}

/** As the TV asks for a film's link. Without the title, the category and the listed id they would be looked up,
 *  and Node does that for a film whose row is not made yet. */
const playLink = (film) => `/api/v2/movie-link?id=${film}&series=0&title=A+film&category=Films&itemId=${film}&itemType=movie`;

/** The first account, and these portals' profiles. Gives the profiles' ids. */
async function setUp(...portals) {
  const account = { name: "Ann", email: "ann@example.invalid", password: crypto.randomBytes(12).toString("hex") };
  access = (await api("POST", "/api/auth/setup", account)).accessToken;
  const ids = [];
  for (const p of portals) ids.push((await api("POST", "/api/profiles", { name: p.name, config: p.config })).id);
  return ids;
}

/** A film, and a channel up to a segment. */
async function plays(film, from) {
  const { js } = await api("GET", playLink(film));
  assert.equal(await api("GET", js.cmd), `the film of ${from.name}`);
  const [channel] = await api("GET", "/api/v2/channels");
  const qualities = String(await api("GET", channel.cmd));
  const quality = qualities.split("\n").find((line) => line.startsWith("/live.m3u8"));
  assert.ok(quality, `a quality in ${qualities}`);
  const list = await api("GET", quality.trim());
  const segment = String(list).split("\n").find((line) => line.includes("/player/"));
  assert.ok(segment, `a segment in ${list}`);
  assert.match(await api("GET", segment.trim()), /^segment [abc]$/);
}

/** Every channel, the films, a film, the channel, the guide, a file kept: what a viewer does. */
async function viewerDoesAll(from) {
  await api("GET", "/api/v2/groups");
  const [channel] = await api("GET", "/api/v2/channels");
  assert.equal(channel.name, `Channel of ${from.name}`);
  const [group] = await api("GET", "/api/v2/refresh-movie-groups");
  const films = await until("the films", async () => {
    const page = await api("GET", `/api/v2/movies?category=${group.id}&page=1`);
    return page.data?.length ? page.data : null;
  });
  assert.equal(films[0].name, `Film of ${from.name}`);
  // Each profile's ids are in a range of their own.
  const film = String(films[0].id);

  await plays(film, from);

  const { url } = await api("GET", `/api/v2/download-link?id=${film}&series=0&title=Kept`);
  const file = await fetch(new URL(url, server.base));
  // Rust also gives the name in UTF-8 (downloads.rs).
  assert.match(file.headers.get("content-disposition"), /^attachment; filename="Kept\.mp4"(; filename\*=UTF-8''Kept\.mp4)?$/);
  assert.equal(await file.text(), `the film of ${from.name}`);

  await api("POST", "/api/v2/refresh-epg");
  await until("the guide", async () => JSON.stringify(await api("GET", "/api/v2/epg")).includes(`News of ${from.name}`));
  assert.equal((await api("GET", "/api/v2/expiry")).expiry, "January 1, 2030");
  return film;
}

/** A playlist in a portal's place: its channel, its film, its guide, each file downloaded once. */
async function playlistPlays(from) {
  await api("GET", "/api/v2/groups");
  const [channel] = await api("GET", "/api/v2/channels");
  assert.equal(channel.name, "Channel of lists");
  const [group] = await api("GET", "/api/v2/refresh-movie-groups");
  const films = await until("the playlist's film", async () => {
    const page = await api("GET", `/api/v2/movies?category=${group.id}&page=1`);
    return page.data?.length ? page.data : null;
  });
  assert.equal(films[0].name, "Film of lists");
  const { js } = await api("GET", playLink(String(films[0].id)));
  assert.equal(await api("GET", js.cmd), "the film of lists");
  await api("POST", "/api/v2/refresh-epg");
  await until("the playlist's guide", async () => JSON.stringify(await api("GET", "/api/v2/epg")).includes("News of lists"));
  assert.equal((await api("GET", "/api/v2/expiry")).expiry, null);
  const { needs, today } = await api("GET", "/api/admin/overview");
  assert.equal(today.provider.askedBy, "rust");
  assert.deepEqual(needs.providerNotes, []);
  assert.deepEqual([from.count("/list.m3u"), from.count("/guide.xml")], [1, 1]);
}

/** The front door answered these itself, as on a real evening, and left none to Node: its own counts
 *  (left_to_node.rs), written when it stops. */
function rustPlayed() {
  const lines = fs.readFileSync(logFile, "utf8").split("\n").filter((line) => line.startsWith("{") && line.includes('"event":"routes"'));
  assert.ok(lines.length, "the counts are in the log");
  const { routes } = JSON.parse(lines[0]);
  for (const route of ["links", "relays", "live"]) {
    assert.ok(routes[route]?.answered > 0, `${route}: ${JSON.stringify(routes)}`);
    assert.equal(routes[route].left, 0, `${route}: ${JSON.stringify(routes[route])}`);
  }
}

const portals = [];
after(() => {
  for (const one of portals) one.close();
  for (const one of folders) fs.rmSync(one, { recursive: true, force: true });
});
/** The end of the server's log, without its many lines alike: polling is one line, with how often. */
function lastLines() {
  const shown = [];
  let before = "", times = 0;
  for (const line of fs.readFileSync(logFile, "utf8").split("\n")) {
    const shape = line.replace(/^\[[^\]]*\] /, "").replace(/\d+ ms/g, "ms");
    if (shape === before) { times++; continue; }
    if (times) shown.push(`  (${times} more like it)`);
    shown.push(line);
    before = shape;
    times = 0;
  }
  if (times) shown.push(`  (${times} more like it)`);
  return shown.join("\n").slice(-20_000);
}

/** A test on a new install. One that fails shows its server's log, and leaves nothing to the next. */
const onNewInstall = (name, body) => test(name, { timeout: 120_000 }, async () => {
  newFolder();
  try {
    await body();
  } catch (error) {
    console.error(`${name}:\n${lastLines()}`);
    throw error;
  } finally {
    server?.child.kill("SIGKILL");
    server = null;
  }
});

onNewInstall("one side asks the portal, over everything a server does", async () => {
  const [one, two, list] = [await portal("one"), await portal("two"), await lists()];
  portals.push(one, two, list);
  const nodeStaysAway = () => {
    const ways = fs.readFileSync(waysOut, "utf8").split("\n").filter(Boolean);
    const toPortals = ways.filter((way) => portals.some((p) => way.endsWith(`:${p.port}`)));
    assert.deepEqual(toPortals, [], "Node opened a connection to a portal");
  };
  const allIsWell = () => {
    nodeStaysAway();
    for (const p of portals) assert.deepEqual(p.wrong, [], `portal ${p.name}`);
  };

  await start();
  const ids = await setUp(one, two, list);

  await api("POST", `/api/profiles/${ids[0]}/activate`);
  await viewerDoesAll(one);
  assert.equal(one.count("handshake"), 1);
  assert.deepEqual(two.asked, [], "not its turn yet");
  assert.deepEqual(list.asked, [], "nor the playlist's");
  allIsWell();

  await api("POST", `/api/profiles/${ids[2]}/activate`);
  // What was under way is answered; from then on the old portal hears nothing.
  await sleep(100);
  const before = one.asked.length;
  await playlistPlays(list);
  assert.equal(one.asked.length, before, "a playlist is there now");
  allIsWell();

  await api("POST", `/api/profiles/${ids[1]}/activate`);
  const film = await viewerDoesAll(two);
  assert.equal(one.asked.length, before, JSON.stringify(one.asked.slice(before)));
  assert.equal(two.count("handshake"), 1);
  allIsWell();
  assert.ok((await stop()) < 8000);

  // Again, with the session there was.
  await start();
  const { js } = await api("GET", playLink(film));
  assert.equal(await api("GET", js.cmd), "the film of two");
  assert.equal(two.count("handshake"), 1, "no new sign-in after a restart");
  assert.equal(one.asked.length, before);
  allIsWell();

  // Killed while the portal has its handshake, which has ended the session there was.
  const askForToken = () => api("GET", "/api/v2/get-token").catch(() => null);
  Object.assign(two, { hangs: true, hasForgotten: true });
  let asking = askForToken();
  await until("the sign-in", () => two.count("handshake") === 2);
  two.token = null;
  await kill();
  await asking;
  Object.assign(two, { hangs: false });
  await start();
  const link = playLink(film);
  const refused = await fetch(new URL(link, server.base), { headers: { authorization: `Bearer ${access}` } });
  assert.equal(refused.ok, false);
  assert.equal(two.count("handshake"), 2, "not at the start: the wait holds");
  const { needs, today } = await api("GET", "/api/admin/overview");
  assert.equal(today.provider.askedBy, "rust");
  assert.equal(today.provider.signIn.why, "refused");
  assert.equal(needs.providerNotes.length, 1);
  await kill();
  letTheWaitPass();
  await start();
  assert.equal(await api("GET", (await api("GET", link)).js.cmd), "the film of two");
  assert.equal(two.count("handshake"), 3, "one sign-in, when the wait is over");
  two.hasForgotten = false;
  nodeStaysAway();

  // The portal takes a sign-in and says nothing; now the server is told to end.
  two.hangs = true;
  asking = askForToken();
  await until("the sign-in", () => two.count("handshake") === 4);
  const took = await stop();
  await asking;
  assert.ok(took < 8000, `${took} ms`);
  nodeStaysAway();
  rustPlayed();
});

// ---- there and back ----------------------------------------------------------------------------
/** Changes the data folder of a server that is stopped. */
function change(sql) {
  const db = new DatabaseSync(path.join(folder, "data/database.db"));
  db.exec(sql);
  db.close();
}
const storedToken = () => {
  const db = new DatabaseSync(path.join(folder, "data/database.db"));
  const rows = db.prepare("SELECT token FROM tokens").all();
  db.close();
  return rows.map((row) => row.token);
};

/**
 * Node signs in once; then Rust, then Node again go on. `before`: what happens before each of the two takes
 * over. `signIns`: the handshakes that may follow the first, with whether they bring a new token.
 */
const handover = (what, { before = () => {}, signIns = 0, isNew = false }) =>
  onNewInstall(`there and back: ${what}`, async () => {
    const p = await portal("one");
    portals.push(p);
    await start("node");
    const [id] = await setUp(p);
    await api("POST", `/api/profiles/${id}/activate`);
    const film = await viewerDoesAll(p);
    assert.equal(p.count("handshake"), 1);
    const first = p.token;
    p.givesOne = true;
    for (const side of ["rust", "node"]) {
      await stop();
      assert.deepEqual(storedToken(), [p.token], `before ${side}: the token is there for it`);
      before(p, side);
      fs.writeFileSync(waysOut, "");
      await start(side);
      await plays(film, p);
      await plays(film, p);
      assert.equal(p.count("handshake"), 1 + signIns, `${side}: handshakes`);
      if (side === "rust") {
        const ways = fs.readFileSync(waysOut, "utf8").split("\n");
        assert.ok(!ways.some((way) => way.endsWith(`:${p.port}`)), "Node opened a connection to the portal");
      }
    }
    assert.equal(p.token !== first, isNew);
    assert.deepEqual(p.wrong, []);
    await stop();
    p.close();
  });

handover("the session goes on", {});
handover("nothing is noted beside the token", { before: () => change("DELETE FROM system_config WHERE key = 'stalker_session'") });
handover("the note is of another secret", { before: () => change(`UPDATE system_config SET value = '{"enc":"damaged"}' WHERE key = 'stalker_session'`) });
// Refused once, though the session lives: a handshake is tried, brings nothing, and the session goes on.
handover("a question is refused at the switch", { before: (p, side) => { if (side === "rust") p.refuses = 1; }, signIns: 1 });
// The portal has forgotten the session: one new one.
handover("the session is over at the switch", { before: (p, side) => { if (side === "rust") Object.assign(p, { token: null, hasForgotten: true }); }, signIns: 1, isNew: true });
