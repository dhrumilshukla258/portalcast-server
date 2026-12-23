// The titles of the catalog in both real programs, on one data folder: kept by Node, then by the Rust front door
// (PORTALCAST_TITLES=rust, rust/src/title_side.rs), then by Node again, against stand-ins for a portal, TMDB and
// Jellyfin and a small folder of films. The same days are lived once by Node alone, once by Rust alone, and once more
// with most of Admin's pages left to Node. Then:
//   - the rows are the same: titles, tags, people, My Library, merges, what is kept of TMDB;
//   - what an admin chose (a match, a picture), My List and viewers' progress are all there, also of a title that the
//     portal took out and gave back; and one program takes back what was chosen in the other (a merge, a match);
//   - Rust asks TMDB nothing that Node did not, nor more often;
// and with Rust alone: the server stopped in the middle of a pass; TMDB away for a whole pass; and the daily comparison
// (days of two seconds, PORTALCAST_TEST_LISTS_DAY_MS) that hides a title, which then comes back, and that believes a
// provider's short list only the second time; a chosen match that comes back while TMDB is away; and Node after that, which
// has nothing to ask.
// The provider's lists are Rust's throughout: lists.test.mjs is about those.
//
// Run: node --test rust/tests/both/titles.test.mjs   (after `cargo build` and `npm run build`)
// PORTALCAST_TEST_TMDB, which both programs take for a server on this machine only, is where the stand-in listens.
import assert from "node:assert/strict";
import crypto from "node:crypto";
import fs from "node:fs";
import path from "node:path";
import { describe, test } from "node:test";
import { film, listen, onNewInstall, portal, show, sleep, textOf, until } from "./install.mjs";

const hex = (n) => n.toString(16).padStart(32, "0");

// ---- outside -------------------------------------------------------------------------------------
const json = (res, body, status = 200) => res.writeHead(status, { "content-type": "application/json" }).end(JSON.stringify(body));

/** `films`, `shows`: what it has, id -> name. A name in `refused` gets a 500, all do while `isAway`. */
async function tmdb(films, shows = {}) {
  const me = { films, shows, refused: new Set(), isAway: false, asked: [], key: crypto.randomBytes(24).toString("hex") };
  const people = (id) => ({
    cast: [{ id: 11, name: "Ann Actor", character: "Lead", order: 0, gender: 1, profile_path: "/ann.jpg" }, { id: 1000 + id, name: `Player ${id}`, character: "Friend", order: 1, gender: 2 }],
    crew: [{ id: 13, name: "Dee Rector", job: "Director", gender: 1 }, { id: 14, name: "Wes Writer", job: "Screenplay", gender: 2 }],
  });
  const both = (id) => ({
    id, original_language: "en", overview: `What happens in ${id}.`, poster_path: `/p${id}.jpg`, backdrop_path: `/b${id}.jpg`, genres: [{ id: 18, name: "Drama" }], vote_average: 7.36, vote_count: 812, credits: people(id),
    videos: { results: [{ site: "YouTube", type: "Trailer", key: `t${id}`, official: true }] }, tagline: "Look again",
    images: { backdrops: [{ file_path: `/w${id}.jpg`, width: 3840, vote_average: 5 }], logos: [{ file_path: `/l${id}.png`, iso_639_1: "en", vote_average: 1 }] },
  });
  const details = {
    movie: (id) => ({ ...both(id), title: me.films[id], original_title: me.films[id], release_date: "2020-03-04", production_countries: [{ iso_3166_1: "CA", name: "Canada" }], keywords: { keywords: [{ id: 10051, name: "heist" }] },
      release_dates: { results: [{ iso_3166_1: "US", release_dates: [{ certification: "PG-13" }] }] }, runtime: 101, production_companies: [{ name: "Studio One" }], external_ids: {} }),
    tv: (id) => ({ ...both(id), name: me.shows[id], original_name: me.shows[id], first_air_date: "2020-09-01", origin_country: ["IN"], keywords: { results: [] }, content_ratings: { results: [] }, episode_run_time: [42], networks: [{ name: "Net One" }],
      created_by: [{ id: 21, name: "Cre Ator", gender: 2 }], aggregate_credits: { cast: [{ id: 22, name: "Sho Star", roles: [{ character: "Boss" }], order: 0, gender: 1 }] }, external_ids: {} }),
  };
  const namesOf = { movie: () => me.films, tv: () => me.shows };
  const port = await listen((req, res) => {
    const at = new URL(req.url, "http://tmdb"), ask = req.url.replace(/^\/3/, "");
    if (req.headers.authorization !== `Bearer ${me.key}`) return json(res, { status_message: "Invalid API key" }, 401);
    const [, kind, id] = /^\/(movie|tv)\/(\d+)\?/.exec(ask) ?? [];
    const [, searched] = /^\/search\/(movie|tv)\?/.exec(ask) ?? [];
    // What Home's lists ask on their own is no part of this.
    if (!kind && !searched && !ask.startsWith("/find/")) return me.isAway ? json(res, {}, 503) : json(res, { results: [], images: {} });
    me.asked.push(ask);
    if (me.isAway) return json(res, {}, 503);
    if (kind) return namesOf[kind]()[id] ? json(res, details[kind](Number(id))) : json(res, {}, 404);
    if (!searched) return json(res, { movie_results: [], tv_results: [] });
    const query = at.searchParams.get("query");
    if (me.refused.has(query)) return json(res, {}, 500);
    const hits = Object.entries(namesOf[searched]()).filter(([, name]) => name.toLowerCase() === query.toLowerCase());
    json(res, { page: 1, results: hits.map(([hit, name]) => (searched === "movie"
      ? { id: Number(hit), title: name, original_title: name, release_date: "2020-03-04", popularity: 5 } : { id: Number(hit), name, original_name: name, first_air_date: "2020-09-01", popularity: 5 })) });
  });
  me.address = `http://127.0.0.1:${port}/3`;
  return me;
}

/** One film and one show with one episode. */
async function jellyfin() {
  const FILMS = "a".repeat(32), SHOWS = "b".repeat(32), key = crypto.randomBytes(16).toString("hex");
  const source = (n, Path) => ({ Id: hex(n), Path, Container: "mkv", Size: 1000 + n, RunTimeTicks: 54_000_000_000, MediaStreams: [
    { Type: "Video", Codec: "h264", Index: 0, Width: 1920, Height: 800, VideoRangeType: "SDR" }, { Type: "Audio", Codec: "ac3", Index: 1, Language: "eng", Channels: 6, IsDefault: true }] });
  const items = {
    [FILMS]: { Movie: [{ Id: hex(1), Name: "Harbor Lights", Type: "Movie", ProductionYear: 2020, Overview: "Lights.", ProviderIds: { Tmdb: "30001" }, ImageTags: { Primary: "tag-1" }, MediaSources: [source(2, "/films/Harbor Lights.mkv")] }] },
    [SHOWS]: {
      Series: [{ Id: hex(3), Name: "Tidewater", Type: "Series", ProductionYear: 2020, ProviderIds: { Tmdb: "30002" } }],
      Episode: [{ Id: hex(4), Name: "First Tide", Type: "Episode", SeriesId: hex(3), ParentIndexNumber: 1, IndexNumber: 1, MediaSources: [source(5, "/shows/Tidewater/S01E01.mkv")] }],
    },
  };
  const port = await listen((req, res) => {
    if (req.headers["x-emby-token"] !== key) return json(res, {}, 401);
    const at = new URL(req.url, "http://jellyfin");
    if (at.pathname === "/System/Info") return json(res, { ServerName: "Stand-in", Version: "1" });
    if (at.pathname === "/Library/VirtualFolders") return json(res, [{ Name: "Films there", ItemId: FILMS, CollectionType: "movies" }, { Name: "Shows there", ItemId: SHOWS, CollectionType: "tvshows" }]);
    if (at.pathname !== "/Items") return json(res, {}, 404);
    const all = items[at.searchParams.get("ParentId")]?.[at.searchParams.get("IncludeItemTypes")] ?? [];
    json(res, { Items: all.slice(Number(at.searchParams.get("StartIndex"))), TotalRecordCount: all.length });
  });
  return { address: `http://127.0.0.1:${port}`, key };
}

// ---- the server ----------------------------------------------------------------------------------
/** A JSON column, whichever side wrote it. */
const read = (value) => { try { return JSON.parse(value); } catch { return value; } };
const PNG = Buffer.from("iVBORw0KGgoAAAANSUhEUgAAAAEAAAABCAYAAAAfFcSJAAAADUlEQVR42mNk+M9QDwADhgGAWjR9awAAAABJRU5ErkJggg==", "base64");
/** What ffprobe says of every file here: the image the tests run on need not have it. */
const PROBED = { format: { format_name: "matroska,webm", duration: "5400.5" }, streams: [{ index: 0, codec_type: "video", codec_name: "h264", width: 1920, height: 800 }, { index: 1, codec_type: "audio", codec_name: "aac", channels: 2, tags: { language: "eng" }, disposition: { default: 1 } }] };

/** What this rehearsal adds to an install: films' files, a program that says what is in them, and its rows. */
function withTitles({ folder, start: startWith, api, signUp, sql }) {
  for (const name of ["media", "bin"]) fs.mkdirSync(path.join(folder, name));
  fs.writeFileSync(path.join(folder, "bin/ffprobe"), `#!/bin/sh\necho '${JSON.stringify(PROBED)}'\n`, { mode: 0o755 });

  /** `titles`: which side keeps them. */
  const start = (titles, films, more = {}) => startWith({
    PATH: `${path.join(folder, "bin")}:${process.env.PATH}`, PORTALCAST_LISTS: "rust", PORTALCAST_TITLES: titles, PORTALCAST_TEST_TMDB: films.address, ...more,
  });
  const set = (key, value) => api("PUT", `/api/admin/settings/${key}`, { value });

  const all = (text) => sql((db) => db.prepare(text).all().map((row) => ({ ...row })));

  /** The first account, the portal, TMDB, and nothing that would ask anyone else. `words`: tags of the portal's own. */
  async function setUp(p, films, words = []) {
    await signUp();
    // IMDb's file of ratings was read today.
    sql((db) => db.prepare("INSERT OR REPLACE INTO system_config (key, value, createdAt, updatedAt) VALUES ('imdb_ratings_synced_at', ?, '2026-12-22 10:00:00.000 +00:00', '2026-12-22 10:00:00.000 +00:00')").run(String(Date.now())));
    await set("tvmazeEnabled", false);
    await set("mediaRoots", [path.join(folder, "media")]);
    // Before any title is cleaned.
    await api("PUT", "/api/admin/title-words/1", { tags: { add: words } });
    await set("tmdbToken", films.key);
    await api("PUT", "/api/profiles/1", { name: p.name, config: p.config });
    await api("POST", "/api/profiles/1/activate");
    await api("GET", "/api/v2/refresh-movie-groups");
    const wanted = Object.values(p.shelves).flat().length;
    await until("the lists", () => all("SELECT value FROM xtream_cache WHERE key GLOB 'vod_streams_[0-9]*' OR key GLOB 'series_list_[0-9]*'").flatMap((row) => read(textOf(row.value))).length >= wanted);
  }

  async function upload(id) {
    const form = new FormData();
    form.set("kind", "poster");
    form.set("file", new Blob([PNG], { type: "image/png" }), "mine.png");
    await api("POST", `/api/admin/titles/${id}/images/upload`, form);
  }

  const title = (id) => sql((db) => { const row = db.prepare("SELECT * FROM content_meta WHERE id = ?").get(id); return row ? { ...row, artLocked: read(row.artLocked) } : null; });
  const config = (key) => { const row = sql((db) => db.prepare("SELECT value FROM system_config WHERE key = ?").get(key)); return row ? read(row.value) : null; };

  /** Everything titles are, without what differs between two runs: times (only whether there is one), row numbers. */
  function rows() {
    const times = ["enrichedAt", "backdropCheckedAt", "detailsCheckedAt", "ratingsCheckedAt", "omdbCheckedAt", "lastScanAt", "matchedAt", "missingSince", "probedAt"];
    const plain = (table, order, parsed = [], left = []) => all(`SELECT * FROM ${table} ORDER BY ${order}`).map((row) => {
      for (const key of ["createdAt", "updatedAt", ...left]) delete row[key];
      for (const key of times) if (key in row) row[key] = row[key] !== null;
      for (const key of parsed) row[key] = read(row[key]);
      return row;
    });
    const tags = (table) => all(`SELECT contentId, value, isRepresentative FROM ${table} ORDER BY contentId, value`);
    const isTitles = "key GLOB 'tmdb_*' OR key GLOB 'tvmaze_*'";
    const found = {
      titles: plain("content_meta", "id", ["artLocked"]),
      genres: tags("content_genres"), countries: tags("content_countries"), themes: tags("content_themes"),
      people: all("SELECT t.titleKey, t.kind, t.role, t.sortOrder, p.name, p.tmdbPersonId, p.photo, p.gender FROM title_people t JOIN people p ON p.id = t.personId ORDER BY t.titleKey, t.kind, t.sortOrder, p.name"),
      // Its line counts what one scan found, and how many there were is chance.
      libraries: plain("libraries", "id", ["folders"], ["lastScanSummary"]),
      items: plain("local_items", "id", ["art", "nfo"]),
      files: plain("media_files", "id", ["nfo", "audioTracks", "subtitleTracks", "sidecars", "keyframes"], ["mtimeMs"]),
      answers: Object.fromEntries(all(`SELECT key, value FROM xtream_cache WHERE ${isTitles} ORDER BY key`).map((row) => [row.key, read(textOf(row.value))])),
      merges: config("title_merges")?.map(({ at, ...merge }) => merge), steps: config("meta_fixup_steps"),
      kept: Object.fromEntries(all("SELECT key, value FROM system_config WHERE key GLOB 'kept_title:*' ORDER BY key").map((row) => [row.key, read(row.value)])),
      was: Object.fromEntries(all("SELECT key, value FROM system_config WHERE key GLOB 'title_was:*' ORDER BY key").map((row) => [row.key, read(row.value)])),
      hidden: Object.keys(config("hidden_titles") ?? {}).sort(),
      hiddenAt: all("SELECT key FROM system_config WHERE key GLOB 'hidden_at:*' ORDER BY key").map((row) => row.key),
      list: all("SELECT userId, profileId, contentId FROM user_list ORDER BY contentId"),
      progress: all("SELECT userId, mediaId, progress FROM user_progress ORDER BY mediaId"),
    };
    // A picture's address ends in the second it was stored in.
    const text = JSON.stringify(found).replaceAll(JSON.stringify(folder).slice(1, -1), "folder").replace(/local-art:([^":]+:[a-z]+):\d+/g, "local-art:$1:v").replace(/"v":\d+/g, "\"v\":1").replace(/"poster\.\d+\.png"/g, "\"poster.png\"");
    return JSON.parse(text);
  }

  /** Waits until `isDone`, and then until nothing changes any more. */
  async function settled(what, isDone) {
    await until(what, isDone);
    let before = "";
    await until(`${what}, and the end of it`, async () => {
      const now = JSON.stringify(rows());
      if (now === before) return true;
      before = now;
      await sleep(600); // longer than the pause between two titles of a pass
      return false;
    });
  }

  return { start, set, setUp, all, title, config, upload, rows, settled };
}

const isMatched = (title, id) => title?.source === "tmdb" && title.enrichedAt !== null && (id === undefined || title.tmdbId === id);
const opened = (id, category) => `/api/v2/movies?movieId=${id}&category=${category}&page=1`;

/** What an admin chose for a title is on its row: the match, and the own picture, whose file is there. */
function assertKept(install, id, tmdbId) {
  const row = install.title(id);
  assert.equal(row.tmdbIdLocked, tmdbId, `${id}: its pin`);
  assert.equal(row.tmdbId, tmdbId, `${id}: matched to what it is pinned to`);
  assert.match(row.poster, new RegExp(`^local-art:c${id}:poster:`), `${id}: its own picture`);
  // Rust gives every picture a name of its own (custom_art.rs), Node writes over the old one.
  assert.match(row.artLocked?.poster ?? "", /^poster(\.\d+)?\.png$/, `${id}: the lock`);
  assert.ok(fs.existsSync(path.join(install.folder, "data/custom-art", id, row.artLocked.poster)), `${id}: the file`);
}

// ---- three days ----------------------------------------------------------------------------------
/** Admin's settings, users, content and IPTV pages (title words among them), and the downloads, are Node's. */
const ADMIN_IN_NODE = { RUST_LEAVE: "settings,users,content,downloads,profiles" };

/** `sides`: who keeps the titles on each of three days. `more`: of the environment. Gives the rows after each, and what TMDB was asked on it. */
async function threeDays(install, sides, more) {
  const { stop, setUp, api, set, sql, all, title, config, watched, upload, rows, settled, log } = install;
  const start = (side, films) => install.start(side, films, more);
  const p = await portal("one", {
    12: [film(506, "Nobody Knows Zorblat"), film(505, "Amber Tide"), film(503, "Copper Moon sürüm"), film(502, "Glass Orchard Tamil"), film(501, "Glass Orchard Hindi 4K")],
    13: [film(510, "Lost Compass yapım"), film(508, "Night Ferry"), film(504, "Slate Harbor")],
    14: [show(601, "Lantern Bay")],
  });
  const films = await tmdb(
    { 20501: "Glass Orchard", 20503: "Copper Moon", 20504: "Slate Harbor", 20505: "Amber Tide", 20507: "Paper Lighthouse", 20508: "Night Ferry", 20509: "Another Compass", 20511: "Velvet Quarry", 20514: "Another Slate", 20518: "Another Ferry", 30001: "Harbor Lights", 30003: "Salt Garden", 30004: "Iron Meadow" },
    { 20601: "Lantern Bay", 20603: "Harbor Song", 30002: "Tidewater" },
  );
  const server = await jellyfin();
  const media = path.join(install.folder, "media");
  const days = [];
  const endDay = async () => {
    await stop();
    const text = JSON.stringify(rows()).replaceAll(`127.0.0.1:${p.port}`, "portal").replaceAll(server.address, "jellyfin");
    days.push({ rows: JSON.parse(text), asked: films.asked });
    films.asked = [];
  };
  const ran = async (name) => {
    const job = async () => (await api("GET", "/api/admin/jobs")).items.find((one) => one.name === name);
    const before = (await job())?.lastEnd;
    await api("POST", `/api/admin/jobs/${name}/run`);
    const done = await until(`the job ${name}`, async () => { const now = await job(); return now?.lastEnd && now.lastEnd !== before && !now.running && !now.queued ? now : null; });
    assert.equal(done.lastError ?? null, null, name);
  };
  const isRead = (id) => all("SELECT name FROM local_items WHERE matchedAt IS NOT NULL").some((item) => item.name === id);
  /** The only one there is. */
  const undoMerge = async () => {
    const merges = config("title_merges");
    assert.equal(merges.length, 1);
    await api("DELETE", `/api/admin/title-merges?from=${encodeURIComponent(merges[0].from)}`);
    assert.deepEqual(config("title_merges"), []);
  };

  // The first fill. TMDB does not answer for one title, and does not know another.
  films.refused.add("Amber Tide");
  await start(sides[0], films);
  await setUp(p, films, ["sürüm"]);
  // Node leaves one that is asked for during another out, and that one may have begun before the lists were there.
  let askedAt = 0;
  await until("the first titles", async () => {
    if (all("SELECT id FROM content_meta").length === 9) return true;
    if (Date.now() - askedAt > 4000) {
      askedAt = Date.now();
      await api("POST", "/api/admin/content-meta/enrich");
    }
    return false;
  });
  await settled("the first pass", () => isMatched(title("series_601"), 20601));
  assert.equal(title("movie_505").enrichedAt, null, "nobody answered for it: open");
  assert.equal(title("movie_503").trimmedName, "Copper Moon", "a changed word in another script");
  fs.writeFileSync(path.join(media, "Salt Garden (2020).mkv"), "a film");
  const library = await api("POST", "/api/admin/libraries", { name: "Shelf", kind: "movies", folders: [media] });
  await until("the first library", () => isRead("Salt Garden"));
  // An admin's work, and what a viewer has.
  await api("POST", "/api/admin/titles/movie_504/match", { tmdbId: 20514 });
  await api("POST", "/api/admin/titles/movie_508/match", { tmdbId: 20518 });
  for (const id of ["movie_504", "movie_508", "movie_501"]) await upload(id);
  await api("POST", "/api/admin/titles/movie_506/merge", { into: "movie_501" });
  const listed = ["movie_501", "movie_504", "movie_508", "movie_L1", "series_601"];
  for (const id of listed) await api("PUT", `/api/user/list/${id}`);
  const seen = ["movie_504", "movie_505", "movie_508", "movie_L1", "series_601"];
  watched(seen);
  // The portal takes one out; whoever opens it finds it gone.
  const [ferry] = p.shelves[13].splice(1, 1);
  await api("GET", opened(508, 13));
  await settled("the end of Night Ferry", () => !title("movie_508") && config("kept_title:movie_508"));
  await endDay();

  // It is back, there are new ones, and TMDB answers for all. An admin and a viewer go on.
  films.refused.clear();
  p.shelves = { 12: [film(507, "Paper Lighthouse"), show(603, "Harbor Song"), ...p.shelves[12]], 13: [ferry, ...p.shelves[13]], 14: p.shelves[14] };
  await start(sides[1], films);
  await settled("the second pass", () => isMatched(title("movie_505"), 20505) && isMatched(title("movie_507"), 20507) && isMatched(title("movie_508"), 20518) && isMatched(title("series_603"), 20603));
  assertKept(install, "movie_508", 20518);
  assert.ok(!config("kept_title:movie_508"), "on its row again");
  fs.writeFileSync(path.join(media, "Iron Meadow (2020).mkv"), "another film");
  await api("POST", `/api/admin/libraries/${library.id}/scan`);
  await until("the second film of the library", () => isRead("Iron Meadow"));
  await set("jellyfinUrl", server.address);
  await set("jellyfinApiKey", server.key);
  await upload("movie_507");
  await api("POST", "/api/admin/titles/movie_510/match", { tmdbId: 20509 });
  await undoMerge();
  assert.notEqual(title("movie_506").groupKey, title("movie_501").groupKey, "a title of its own again");
  await api("POST", "/api/admin/titles/movie_507/merge", { into: "movie_505" });
  await api("PUT", "/api/admin/title-words/1", { tags: { add: ["sürüm", "yapım"] } });
  await until("the title with the new word", () => title("movie_510").trimmedName === "Lost Compass");
  p.shelves[13] = p.shelves[13].filter((one) => one.id !== "504");
  await api("GET", opened(504, 13));
  await until("the end of Slate Harbor", () => !title("movie_504") && config("kept_title:movie_504"));
  // Its libraries are read three seconds after the last change.
  await until("Jellyfin's titles", () => isRead("Harbor Lights") && isRead("Tidewater"));
  await until("the end of the scan", async () => !(await api("GET", "/api/admin/libraries")).scanning);
  for (const name of ["provider-dates", "people"]) await ran(name);
  if (sides[1] === "rust") {
    // More than a tenth of these few cast lists are unused: Rust's first run waits a week with them, in case it is the
    // titles that were lost (people_jobs.rs `decide`). As if that week were over.
    const waits = config("people_tidy_titles");
    assert.ok(waits?.refusedAt, "the unused lists wait");
    waits.refusedAt -= 8 * 86_400_000;
    sql((db) => db.prepare("UPDATE system_config SET value = ? WHERE key = 'people_tidy_titles'").run(JSON.stringify(waits)));
    await ran("people");
  }
  await settled("the second day", () => true);
  await endDay();

  // The other one is back, too.
  p.shelves = { ...p.shelves, 13: [film(511, "Velvet Quarry"), film(504, "Slate Harbor"), ...p.shelves[13]] };
  await start(sides[2], films);
  await settled("the third pass", () => isMatched(title("movie_511"), 20511) && isMatched(title("movie_504"), 20514));
  assert.equal(title("movie_507").groupKey, title("movie_505").groupKey, "the merge holds");
  await undoMerge();
  assert.notEqual(title("movie_507").groupKey, title("movie_505").groupKey);
  // Free again: TMDB has nothing of its name.
  await api("POST", "/api/admin/titles/movie_510/match", { tmdbId: null });
  await settled("the third day", () => true);
  assert.deepEqual([title("movie_510").tmdbId, title("movie_510").tmdbIdLocked], [null, null]);
  await endDay();

  for (const [id, pin] of [["movie_504", 20514], ["movie_508", 20518]]) assertKept(install, id, pin);
  assert.deepEqual(days[2].rows.list.map((row) => row.contentId), listed, "My List");
  assert.deepEqual(days[2].rows.progress.map((row) => [row.mediaId, row.progress]), seen.map((id) => [id, 50]), "what viewers have stays");
  for (const secret of [films.key, server.key]) assert.ok(!log().includes(secret), "no key is in the log");
  return { days, log: log() };
}

/** The same days in four installs at once: by Node alone, handed to Rust and back, so with Admin in Node, by Rust alone. */
async function sameDays() {
  const lived = (name, sides, more = {}) => onNewInstall("titles", `three days: ${name}`, withTitles, (install) => threeDays(install, sides, more));
  const [alone, both, inNode, rust] = await Promise.all([
    lived("Node", ["node", "node", "node"]), lived("Node, Rust, Node", ["node", "rust", "node"]),
    lived("Node, Rust, Node, with Admin in Node", ["node", "rust", "node"], ADMIN_IN_NODE), lived("Rust", ["rust", "rust", "rust"]),
  ]);
  for (const [name, one] of [["Node, Rust, Node", both], ["Node, Rust, Node, with Admin in Node", inNode], ["Rust", rust]]) {
    for (const [i, day] of one.days.entries()) {
      // Table by table: a difference is then short enough to read.
      for (const [table, its] of Object.entries(day.rows)) assert.deepEqual(its, alone.days[i].rows[table], `day ${i + 1}, ${table}: ${name}`);
    }
  }
  const count = (asked) => asked.reduce((n, ask) => n.set(ask, (n.get(ask) ?? 0) + 1), new Map());
  const usual = count(alone.days[1].asked);
  assert.ok(usual.size > 4, "TMDB was asked");
  for (const one of [both, inNode]) {
    for (const [ask, n] of count(one.days[1].asked)) assert.ok(n <= (usual.get(ask) ?? 0), `asked ${n} times, by Node ${usual.get(ask) ?? 0}: ${ask}`);
    const kept = one.log.split("\n").filter((line) => line.includes("titles_kept_by")).map((line) => /"side":"(\w+)"/.exec(line)?.[1]);
    assert.deepEqual(kept, ["node", "rust", "node"]);
  }
  for (const one of [both, inNode, rust]) assert.ok(!one.log.includes("not written here, the front door keeps them"), "nothing in Node tried to write them");
}

// ---- Rust alone ----------------------------------------------------------------------------------
const NAMES = ["Amber", "Birch", "Cedar", "Dahlia", "Ember", "Fjord", "Grove", "Heron", "Islet", "Juniper", "Kestrel", "Lichen"].map((word) => `${word} Hollow`);
const many = NAMES.map((name, i) => film(1000 + i, name));
const manyFilms = () => tmdb(Object.fromEntries(NAMES.map((name, i) => [21000 + i, name])));
const scenarios = {};

scenarios["the server stopped in the middle of a pass"] = async ({ start, stop, setUp, api, sql, all, settled }) => {
  const p = await portal("one", { 12: many });
  const films = await manyFilms();
  await start("rust", films);
  await setUp(p, films);
  await api("POST", "/api/admin/content-meta/enrich");
  const matched = () => all("SELECT id, name, enrichedAt FROM content_meta WHERE source = 'tmdb' ORDER BY id");
  await until("some titles", () => matched().length >= 3);
  assert.ok((await stop()) < 8000);
  const done = matched();
  assert.ok(done.length < many.length, "it was in the middle");
  assert.equal(sql((db) => db.prepare("PRAGMA integrity_check").get().integrity_check), "ok");
  // A title is whole or not there: with its tags and people.
  for (const { id } of done) assert.equal(sql((db) => db.prepare("SELECT COUNT(*) AS n FROM content_genres WHERE contentId = ?").get(id).n), 1, `${id}: its genre`);
  assert.equal(all("SELECT DISTINCT titleKey FROM title_people").length, done.length, "the people of each");
  assert.deepEqual(all("SELECT id FROM content_meta WHERE source != 'tmdb' AND enrichedAt IS NOT NULL"), [], "none counts as not found");
  // Whoever comes next goes on where it ended.
  await start("node", films);
  await settled("all titles", () => matched().length === many.length);
  for (const { name } of done) {
    const asked = films.asked.filter((ask) => ask.startsWith(`/search/movie?query=${encodeURIComponent(name)}&`)).length;
    assert.equal(asked, 1, `${name} was asked for once`);
  }
  await stop();
};

scenarios["TMDB away for a whole pass"] = async ({ start, stop, setUp, api, all, settled }) => {
  const p = await portal("one", { 12: many.slice(0, 4) });
  const films = await manyFilms();
  films.isAway = true;
  await start("rust", films);
  await setUp(p, films);
  await api("POST", "/api/admin/content-meta/enrich");
  await settled("the titles", () => all("SELECT id FROM content_meta").length === 4);
  assert.deepEqual(all("SELECT id FROM content_meta WHERE enrichedAt IS NOT NULL OR source = 'tmdb'"), [], "all are open");
  assert.deepEqual(all("SELECT key FROM xtream_cache WHERE key GLOB 'tmdb_movie_*'"), [], "nothing is kept of no answer");
  films.isAway = false;
  await api("POST", "/api/admin/content-meta/enrich");
  await until("their matches", () => all("SELECT id FROM content_meta WHERE enrichedAt IS NOT NULL AND source = 'tmdb'").length === 4);
  await stop();
};

scenarios["the daily comparison hides a title, and it comes back"] = async (install) => {
  const { start, stop, setUp, api, all, title, config, watched, upload } = install;
  const p = await portal("one", { 12: many.slice(0, 3), 13: many.slice(3, 6) });
  const films = await manyFilms();
  films.films[29000] = "Another Hollow";
  const [id, name] = ["movie_1004", NAMES[4]];
  await start("rust", films);
  await setUp(p, films);
  await api("POST", "/api/admin/content-meta/enrich");
  await until("the titles", () => all("SELECT id FROM content_meta WHERE source = 'tmdb'").length === 6);
  await api("POST", `/api/admin/titles/${id}/match`, { tmdbId: 29000 });
  await upload(id);
  await api("PUT", `/api/user/list/${id}`);
  watched([id]);
  await stop();

  const whole = p.shelves[13];
  p.shelves = { ...p.shelves, 13: whole.filter((one) => `movie_${one.id}` !== id) };
  // The first day compares nothing; the days after it do.
  await start("rust", films, { PORTALCAST_TEST_LISTS_DAY_MS: "2000" });
  await until("the comparison", () => !title(id) && config(`kept_title:${id}`));
  assert.ok(config("hidden_titles")[id], "noted: a viewer has something of it");
  // A page of the portal's is kept for ten minutes, five of these days: a start asks it anew.
  await stop();
  films.asked = [];
  p.shelves = { ...p.shelves, 13: whole };
  // Nothing brings a title back within ten minutes of the comparison that hid it: as if they had passed.
  install.sql((db) => db.prepare("UPDATE system_config SET value = ? WHERE key = ?").run(String(Date.now() - 60_000), `hidden_at:${id}`));
  await start("rust", films);
  await until("its return", () => isMatched(title(id), 29000));
  assertKept(install, id, 29000);
  assert.ok(!films.asked.some((ask) => ask.startsWith(`/search/movie?query=${encodeURIComponent(name)}&`)), "it is looked up by its pin, not by name");
  await until("the note to go", () => !config("hidden_titles")?.[id]);
  assert.deepEqual(all("SELECT contentId FROM user_list"), [{ contentId: id }]);
  assert.deepEqual(all("SELECT mediaId, progress FROM user_progress"), [{ mediaId: id, progress: 50 }]);
  await stop();
};

const isSearchFor = (name) => (ask) => ask.startsWith(`/search/movie?query=${encodeURIComponent(name)}&`);

scenarios["a chosen match comes back while TMDB is away, and Node then has nothing to ask"] = async (install) => {
  const { start, stop, setUp, api, sql, all, title, config, upload, settled, log } = install;
  const p = await portal("one", { 12: many.slice(0, 3), 13: many.slice(3, 6) });
  const films = await manyFilms();
  films.films[29000] = "Another Hollow";
  const [id, name] = ["movie_1004", NAMES[4]];
  await start("rust", films);
  await setUp(p, films);
  await api("POST", "/api/admin/content-meta/enrich");
  await until("the titles", () => all("SELECT id FROM content_meta WHERE source = 'tmdb'").length === 6);
  await api("POST", `/api/admin/titles/${id}/match`, { tmdbId: 29000 });
  await upload(id);
  const [gone] = p.shelves[13].splice(1, 1);
  await api("GET", opened(1004, 13));
  await until("its end", () => !title(id) && config(`kept_title:${id}`));
  await stop();

  // What was kept of TMDB is gone too, as after an admin emptied the cache.
  sql((db) => db.prepare("DELETE FROM xtream_cache WHERE key = 'tmdb_movie_1004'").run());
  p.shelves = { ...p.shelves, 13: [gone, ...p.shelves[13]] };
  [films.isAway, films.asked] = [true, []];
  await start("rust", films);
  await until("its return", () => title(id));
  const open = title(id);
  assert.deepEqual([open.tmdbIdLocked, open.enrichedAt, open.source === "tmdb"], [29000, null, false], "open, with its pin");
  assert.match(open.poster, /^local-art:/, "and its own picture");
  films.isAway = false;
  await api("POST", "/api/admin/content-meta/enrich");
  await until("its match", () => isMatched(title(id), 29000));
  assertKept(install, id, 29000);
  assert.ok(!films.asked.some(isSearchFor(name)), "never searched by its name");
  await settled("the end of the pass", () => true);
  await stop();

  films.asked = [];
  await start("node", films);
  await until("Node's pass", () => log().includes("[MetaEnrich] Series done"));
  await stop();
  assert.deepEqual(films.asked, [], "Node goes on where Rust ended");
  assertKept(install, id, 29000);
};

scenarios["a provider's short list hides nothing until it is said again a day later"] = async (install) => {
  const { start, stop, setUp, api, sql, all, config, watched, rows, settled } = install;
  const p = await portal("one", { 12: many.slice(0, 3), 13: many.slice(3, 10) });
  const films = await manyFilms();
  films.films[29000] = "Another Hollow";
  const id = "movie_1004";
  await start("rust", films);
  await setUp(p, films);
  await api("POST", "/api/admin/content-meta/enrich");
  await until("the titles", () => all("SELECT id FROM content_meta WHERE source = 'tmdb'").length === 10);
  await api("POST", `/api/admin/titles/${id}/match`, { tmdbId: 29000 });
  await api("PUT", `/api/user/list/${id}`);
  watched([id]);
  await settled("the first day", () => true);
  await stop();
  const before = rows();

  p.shelves = { ...p.shelves, 13: p.shelves[13].filter((one) => ["1003", "1005"].includes(one.id)) };
  await start("rust", films, { PORTALCAST_TEST_LISTS_DAY_MS: "2000" });
  await until("the doubt", () => config("content_sweep_doubts")?.vod_streams_13);
  await stop();
  assert.deepEqual(rows(), before, "five of seven are missing: nothing is hidden");

  const doubts = config("content_sweep_doubts");
  doubts.vod_streams_13.at -= 21 * 3_600_000;
  sql((db) => db.prepare("UPDATE system_config SET value = ? WHERE key = 'content_sweep_doubts'").run(JSON.stringify(doubts)));
  await start("rust", films, { PORTALCAST_TEST_LISTS_DAY_MS: "2000" });
  const left = () => all("SELECT id FROM content_meta ORDER BY id").map((row) => row.id);
  await until("the second look", () => left().length === 5);
  await stop();
  assert.deepEqual(left(), ["movie_1000", "movie_1001", "movie_1002", "movie_1003", "movie_1005"]);
  assert.equal(config(`kept_title:${id}`).tmdbIdLocked, 29000, "the chosen match is kept aside");
  assert.ok(config("hidden_titles")[id], "noted: a viewer has something of it");
  assert.deepEqual([rows().list, rows().progress], [before.list, before.progress], "what viewers have stays");
};

scenarios["not without the provider's lists"] = async ({ start, stop, log }) => {
  await start("rust", { address: "" }, { PORTALCAST_LISTS: "node" });
  await stop();
  const line = log().split("\n").find((text) => text.includes("titles_kept_by"));
  assert.equal(JSON.parse(line).side, "node");
  assert.match(JSON.parse(line).why, /PORTALCAST_LISTS/);
};

// Each has its own folder, ports and stand-ins, so they all run at once.
describe("the titles of the catalog", { concurrency: 10 }, () => {
  test("three days: whoever keeps the titles, the rows are Node's", { timeout: 240_000 }, sameDays);
  for (const [name, body] of Object.entries(scenarios)) test(name, { timeout: 240_000 }, () => onNewInstall("titles", name, withTitles, body));
});
