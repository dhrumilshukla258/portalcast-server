// Writes rust/tests/cases/play-link.json: GET /api/v2/movie-link and /api/v2/download-link as Node
// answers them, for rust/crates/play/src/play_link.rs, with a stand-in portal (Stalker, Xtream or an M3U playlist).
//
// Each case is asked twice, from the same start: at Node's own route, and as the front door asks it
// (`door`: the op, its arguments, and what src/infra/providerDoor.ts answered). What the portal was asked
// must be the same both times (`portal`), or this fails.
// A link's random part is TOKEN in `body`; `token` is what it stands for. `left`: Rust leaves it to
// Node, for this reason. `rust`: where Rust does better than Node on purpose, what it answers, and why.
// The stand-in's address and account are written as names. All secrets are made anew by each run.
// Run: node scripts/in-temp.mjs rust/tests/cases/gen-play-link.ts
import crypto from "crypto";
import fs from "fs";
import http from "http";
import os from "os";
import path from "path";
import type { AddressInfo } from "net";

const random = (bytes = 9) => crypto.randomBytes(bytes).toString("hex");
const words = (n: number) => Array.from({ length: n }, () => ["amber", "birch", "cedar", "delta", "ember", "fjord", "grove", "heron"][crypto.randomInt(8)]).join(" ");
const SECRET = words(16);
const FRONT = random(32);
const account = { username: `u${random()}`, password: `p${random()}` };

process.env.SQLITE_DB_PATH = fs.mkdtempSync(path.join(os.tmpdir(), "pc-gen-play-link-"));
process.env.JWT_SECRET = SECRET;
process.env.PORTALCAST_FRONT_TOKEN = FRONT;
process.env.LOG_LEVEL = "fatal";
for (const name of ["TRUSTED_PROXIES", "API_RETRIES", "API_TIMEOUT", "PROVIDER_TIMEOUT", "ALLOW_DIRECT_STREAMS", "HTTP_PROXY", "HTTPS_PROXY", "PORTALCAST_CONTROL_SOCKET", "PORTALCAST_CONTROL_PORT"]) delete process.env[name];
const here = path.dirname(new URL(import.meta.url).pathname.replace(/^\/([A-Za-z]:)/, "$1"));

type Provider = "stalker" | "xtream" | "m3u";
/** What the portal does with a request for a link: a text, a status, or it hangs up. */
type Page = { text?: string; status?: number; type?: string; hangsUp?: true };
interface Case {
  name: string; query: string; route?: "movie-link" | "download-link";
  provider?: Provider; slot?: number;
  /** The portal's answers to requests for a link, one after the other (the last one again and again). */
  pages?: Page[];
  /** The query's `cmd`, and whether it goes sealed. */
  cmd?: string; seal?: boolean;
  viewer?: { userId: number; email?: string };
  offline?: true;
  left?: string;
  rust?: { why: string; status: number; body: string };
}

const E = encodeURIComponent;
const SPAN = 2 ** 48;
const link = (js: Record<string, unknown> | unknown, more: object = {}): Page => ({ text: JSON.stringify({ js, ...more }) });
const CDN = "http://cdn.invalid/m/7.mp4?token=1";
const GOOD = link({ id: "7", cmd: `ffmpeg ${CDN}`, streamer_id: 0, link_id: 12345, load: "0.50", error: "" });
const FAILED = '{"success":false,"error":"Failed to retrieve movie link."}';

/** Every form of the query the apps send or sent, for one provider: `m`, `e` are a film and an episode, `f` a film's file that is in no list. */
function forms(provider: Provider, slot: number, m: string, e: string, f: string, series: string): Case[] {
  const on = { provider, slot };
  const film = `title=${E("The Film")}&category=Action`;
  const at = `${provider}${slot ? `, profile ${slot + 1}` : ""}`;
  return [
    { name: `${at}: the TV, a film`, query: `id=${f}&${film}&itemId=${m}&itemType=movie`, ...on },
    { name: `${at}: the TV, an episode`, query: `id=${e}&series=${series}&title=${E("A Show · S1 E2 · Zwölf & mehr")}&category=${E("Drama, Crime")}&itemId=${e}&itemType=episode`, ...on },
    { name: `${at}: the TV, no category`, query: `id=${e}&series=${series}&title=${E("A Show")}&itemId=${e}&itemType=episode`, ...on },
    { name: `${at}: the TV, an episode without a number`, query: `id=${e}&title=${E("A Show")}&category=Drama&itemId=${e}&itemType=episode`, ...on },
    { name: `${at}: the web, a film`, query: `id=${m}&client=web&title=The+Film&category=10&itemId=${m}&itemType=movie`, ...on },
    { name: `${at}: the web, an episode`, query: `id=${e}&client=web&series=${series}&title=A+Show&category=12&itemId=${e}&itemType=episode`, ...on },
    { name: `${at}: the web goes on with a film`, query: `id=${m}&title=The+Film&category=10`, ...on },
    { name: `${at}: the web goes on with a film's file`, query: `id=${f}&title=The+Film&category=10`, ...on, left: "item" },
    { name: `${at}: an old client, only the id`, query: `id=${m}`, ...on },
    { name: `${at}: an old client, an episode`, query: `id=${e}&series=${series}`, ...on },
    { name: `${at}: a sealed command`, query: `id=${m}&${film}&itemId=${m}`, cmd: `ffmpeg ${CDN}`, seal: true, ...on },
    { name: `${at}: a plain command`, query: `id=${m}&${film}&itemId=${m}`, cmd: "/media/file_7.mpg", ...on },
    { name: `${at}: a film of a hidden category`, query: `id=${Number(m) + 1}&${film}`, ...on, left: "item" },
  ];
}

const S = (name: string, query: string, more: Partial<Case> = {}): Case => ({ name, query, ...more });
const film = "id=7&title=The+Film&category=Action&itemId=5001&itemType=movie";
const answers = (name: string, ...pages: Page[]) => S(`the portal: ${name}`, film, { pages });

function cases(m3u: { movie: string; episode: string }): Case[] {
  const moved = (id: number, slot: number) => String(slot * SPAN + id);
  return [
    ...forms("stalker", 0, "5001", "902", "7", "2"),
    ...forms("stalker", 2, moved(5001, 2), moved(902, 2), moved(7, 2), "2"),
    ...forms("xtream", 0, "5001", "902", "7", "31"),
    ...forms("xtream", 1, moved(5001, 1), moved(902, 1), moved(7, 1), moved(31, 1)),
    ...forms("m3u", 0, m3u.movie, m3u.episode, "7", "1"),
    ...forms("m3u", 1, moved(Number(m3u.movie), 1), moved(Number(m3u.episode), 1), moved(7, 1), "1"),

    answers("a playlist", link({ cmd: "http://cdn.invalid/HLS/7/Index.M3U8?token=1" })),
    answers("beside js", { text: JSON.stringify({ cmd: CDN, js: null }) }),
    answers("no js at all", { text: JSON.stringify({ id: 1, cmd: CDN }) }),
    answers("nothing to play", link({ id: "7", cmd: "", error: "nothing_to_play" })),
    answers("limit reached", link({ id: "7", cmd: "", error: "limit" }, { text: "generated in: 0.01s" })),
    answers("js false", link(false)), answers("js an empty list", link([])), answers("an empty list", { text: "[]" }), answers("an empty object", { text: "{}" }),
    answers("cmd null", link({ cmd: null })), answers("cmd a number", link({ cmd: 7 })), answers("empty twice", { text: '{"js":{"cmd":""},"cmd":""}' }),
    answers("numbers and escapes", { text: '{"z":1.50,"js":{"b":1e2,"10":1,"2":0.10,"cmd":"http:\\/\\/cdn.invalid\\/\\u00e9 \\"x\\".mkv","n":-0,"big":12345678901234567890,"t":"a\\/b\\u0001\\u2028\\ud83d\\ude00"},"text":"\\u0416"}', type: "text/javascript" }),
    { ...answers("a half character", { text: '{"js":{"cmd":"http://cdn.invalid/\\ud800.mkv"}}' }), rust: { why: "no address holds one", status: 500, body: FAILED } },
    { ...answers("an address in both", { text: JSON.stringify({ js: { cmd: CDN }, cmd: "http://cdn.invalid/second.mp4" }) }), rust: { why: "the second address stays here too", status: 200, body: '{"js":{"cmd":"/api/proxy?t=TOKEN"},"cmd":"/api/proxy?t=TOKEN"}' } },
    { ...answers("a list beside the address", { text: JSON.stringify({ js: [], cmd: CDN }) }), rust: { why: "Node leaves the address in it", status: 200, body: '{"js":[],"cmd":"/api/proxy?t=TOKEN"}' } },
    { ...answers("a list for an address", link({ cmd: [CDN] })), rust: { why: "it holds an address", status: 500, body: FAILED } },
    answers("js a text, beside an address", { text: JSON.stringify({ js: "x", cmd: CDN }) }),
    { ...answers("a page", { text: `<html>busy, try ${CDN}</html>`, type: "text/html" }), rust: { why: "no answer of the portal, and it may hold an address", status: 500, body: FAILED } },
    { ...answers("nothing", { text: "" }), rust: { why: "no answer of the portal", status: 500, body: FAILED } },
    { ...answers("null", { text: "null" }), rust: { why: "no answer of the portal", status: 500, body: FAILED } },
    answers("the session ended, then a link", { text: "Authorization failed." }, GOOD),
    answers("the session ended twice", { text: "Authorization failed." }),
    answers("403, then a link", { status: 403, text: "no" }, GOOD), answers("403 twice", { status: 403, text: "no" }), answers("401 twice", { status: 401, text: "no" }),
    answers("404", { status: 404, text: "gone" }), answers("500", { status: 500, text: "x" }), answers("456", { status: 456, text: "x" }),
    answers("429 all the time", { status: 429, text: "slow down" }), answers("hangs up, then a link", { hangsUp: true }, GOOD), answers("hangs up", { hangsUp: true }),
    S("the portal: hangs up, Xtream", film, { provider: "xtream", pages: [{ hangsUp: true }] }), S("the portal: 404, Xtream", film, { provider: "xtream", pages: [{ status: 404, text: "x" }] }),
    S("the portal: another file type, Xtream", film, { provider: "xtream", pages: [{ text: JSON.stringify({ info: { container_extension: "mkv" }, movie_data: {} }) }] }),
    S("the portal: a playlist, Xtream", film, { provider: "xtream", pages: [{ text: JSON.stringify({ movie_data: { container_extension: "m3u8" } }) }] }),
    S("a film that is gone, M3U", film, { provider: "m3u" }),

    S("series=0", `${film}&series=0`), S("series=false", `${film}&series=false`), S("series empty", `${film}&series=`), S("series is a word", `${film}&series=x`),
    S("itemType and series disagree", "id=7&series=2&title=T&category=C&itemId=5001&itemType=movie"), S("itemType of a channel", "id=7&title=T&category=C&itemId=5001&itemType=live"),
    S("itemType movie, an episode without itemId", "id=5001&series=2&title=T&category=C&itemType=movie"), S("itemType episode, without itemId", "id=7&title=T&category=C&itemType=episode"),
    S("a file its details do not name", "id=8&title=T&category=C&itemId=5001"), S("a film nobody opened", "id=7&title=T&category=C&itemId=5011"), S("a film nobody opened, its own id", "id=5011&title=T&category=C&itemId=5011"), S("a film nobody opened, its own id and a command", "id=5011&title=T&category=C&itemId=5011", { cmd: "/media/file_5011.mpg" }),
    S("its file and that file's command", film, { cmd: "/media/file_7.mpg" }), S("its file and another command", film, { cmd: "/media/file_8.mpg" }), S("its file and that file's address", "id=9&title=T&category=C&itemId=5001", { cmd: "http://cdn.invalid/9.mkv", seal: true }), S("its file, but an episode of it", "id=7&series=3&title=T&category=C&itemId=5001&itemType=movie"), S("a film that is a word", "id=x1&title=T&category=C&itemId=x1"),
    S("itemId empty", "id=5001&title=T&category=C&itemId="), S("title empty", "id=5001&title=&category=C&itemId=5001"), S("both empty, an episode", "id=902&series=2&title=&category=&itemId=902"),
    S("no id", "title=T&category=C&itemId=5001"), S("no id, no title", "category="), S("nothing", ""), S("an id that is a word", "id=abc&title=T&category=C&itemId=5001"), S("a number of another form", "id=1e3&title=T&category=C&itemId=5001"), S("an id with a space", "id=%207&title=T&category=C&itemId=5001"),
    S("an episode known, under another number", "id=903&series=4"), S("an episode known", "id=903&series=3", { left: "episode_label" }), S("an episode known, with a title", "id=903&series=3&title=T", { left: "episode_label" }), S("an episode known, all given", "id=903&series=3&title=T&category=C"), S("an episode, the id a word", "id=abc&series=3"), S("an episode, the id in another form", "id=0x1&series=3", { left: "odd_id" }),
    S("a listed film without a genre", "id=5005"), S("a listed film whose name is a number", "id=5006", { left: "odd_value" }), S("a film whose list is gone", "id=5007", { left: "item" }), S("a film whose category is gone", "id=5008", { left: "item" }), S("a film nobody knows", "id=5009", { left: "item" }), S("a word for a film", "id=abc", { left: "item" }),
    S("names nobody reads", `${film}&token=x&foo=1&foo=2&&=&raw=1`), S("a name in another spelling", "%69d=7&title=T&category=C&itemId=5001"), S("a title in all scripts", `id=7&title=${E("Ünï – 映画 😀 \"q\" \\ 100%")}&category=${E("Боевик")}&itemId=5001`),
    S("id twice", "id=7&id=8&title=T&category=C&itemId=1", { left: "shape" }), S("a broken escape", "id=7&title=100%&category=C&itemId=1", { left: "shape" }),
    S("download=0", `${film}&download=0`), S("download empty", `${film}&download=`), S("download=1", `${film}&download=1`, { left: "download" }), S("download=true", `${film}&download=true`, { left: "download" }),
    S("a file of My Library", "id=LF7&title=T&category=local", { left: "local_file" }), S("almost a file of My Library", "id=LF7x&title=T&category=C&itemId=L7"),
    S("a command that is empty", `${film}&cmd=`), S("a plain address", film, { cmd: CDN }), S("a sealed command of a player", film, { cmd: "ffrt http://localhost/ch/7_é", seal: true }),
    S("a forged seal", film, { cmd: "sealed:AAAABBBBCCCCDDDDEEEEFFFFGGGGHHHHIIIIJJJJKKKKLLLL" }), S("an empty seal", film, { cmd: "sealed:" }), S("a seal not well formed", film, { cmd: "sealed:AA AA", left: "sealed" }),
    S("a viewer without an email", film, { viewer: { userId: 12 } }), S("a viewer whose email is empty", film, { viewer: { userId: 12, email: "" } }),

    S("a film", "id=7&isSeries=false&title=The+Film", { route: "download-link" }), S("an episode", "id=902&isSeries=true&series=2&title=A+Show+S01E02", { route: "download-link" }), S("isSeries=1", "id=902&isSeries=1&series=", { route: "download-link" }), S("isSeries=yes", "id=902&isSeries=yes", { route: "download-link" }),
    S("a sealed command", "id=7&isSeries=false&title=T", { route: "download-link", cmd: CDN, seal: true }), S("a plain command", "id=7&isSeries=false&title=T", { route: "download-link", cmd: "/media/file_7.mpg" }), S("a forged seal", "id=7", { route: "download-link", cmd: "sealed:AAAA" }), S("a seal not well formed", "id=7", { route: "download-link", cmd: "sealed:A", left: "sealed" }),
    S("no id", "title=T", { route: "download-link" }), S("an empty id", "id=&title=T", { route: "download-link" }), S("a title in all scripts", `id=7&title=${E("映画 \"q\" \\ \u007f😀")}`, { route: "download-link", left: "shape" }), S("a title with quotes", `id=7&title=${E("映画 \"q\" \\ 😀 / é")}`, { route: "download-link" }), S("My Library", "id=LF7&title=T", { route: "download-link" }), S("title twice", "id=7&title=a&title=b", { route: "download-link", left: "shape" }), S("the second profile", `id=${moved(7, 2)}`, { route: "download-link", slot: 2 }),

    S("known to be down: a film", film, { offline: true }), S("known to be down: an episode", "id=902&series=2", { offline: true }), S("known to be down: nothing to look up", "id=5009", { offline: true }), S("known to be down: My Library", "id=LF7", { offline: true, left: "local_file" }), S("known to be down: a download", "id=7", { offline: true, route: "download-link" }), S("known to be down: Xtream", film, { offline: true, provider: "xtream" }),
  ];
}

const PLAYLIST = `#EXTM3U
#EXTINF:-1 tvg-id="" group-title="Movies",The Film (2020)
http://cdn.invalid/movie/a/b/5001.mp4
#EXTINF:-1 tvg-id="" group-title="Movies",Another Film (2021)
http://cdn.invalid/movie/a/b/5002.mkv
#EXTINF:-1 group-title="Shows",A Show S01E01
http://cdn.invalid/series/a/b/901.mp4
#EXTINF:-1 group-title="Shows",A Show S01E02
http://cdn.invalid/series/a/b/902.mp4
`;

async function main() {
  // The waits before a retry, cut to nothing; the timers are kept to be run by hand.
  const later = globalThis.setTimeout, every = globalThis.setInterval;
  (globalThis as any).setTimeout = (fn: any, ms?: number, ...args: any[]) => later(fn, ms && ms >= 1000 && /httpClient\.ts/.test(new Error().stack ?? "") ? 0 : ms, ...args);

  let pages: Page[] = [], asked: string[] = [];
  const stub = http.createServer((req, res) => {
    const url = new URL(req.url!, "http://portal.invalid"), q = url.searchParams;
    const action = q.get("action") ?? "";
    const send = (page: Page) => page.hangsUp ? void req.socket.destroy() : void res.writeHead(page.status ?? 200, { "Content-Type": page.type ?? "application/json" }).end(page.text ?? "");
    if (url.pathname === "/list.m3u") return send({ text: PLAYLIST, type: "audio/x-mpegurl" });
    // Of a session only what it is: the rest says who asks, and when.
    const said = q.get("type") === "stb" ? [["action", action]] : [...q].filter(([k]) => !["username", "password", "uid", "JsHttpRequest"].includes(k));
    asked.push(`${req.method} ${url.pathname}?${said.map(([k, v]) => `${k}=${v}`).join("&")}`);
    if (action === "handshake") return send(link({ token: random(), random: "r" }));
    if (action === "get_profile") return send(link({ id: 1, status: 0 }));
    const page = pages.length > 1 ? pages.shift()! : pages[0];
    if (page) return send(page);
    if (action === "create_link") return send(GOOD);
    if (action === "get_vod_info") return send({ text: JSON.stringify({ info: {}, movie_data: { container_extension: "mkv" } }) });
    if (action === "get_series_info") return send({ text: JSON.stringify({ episodes: { 1: [{ id: "901", container_extension: "avi" }, { id: 902, container_extension: "mkv" }] } }) });
    send({ text: "{}" });
  });
  await new Promise<void>((done) => stub.listen(0, "127.0.0.1", done));
  const port = (stub.address() as AddressInfo).port;
  const named = (text: string) => text.replaceAll(`127.0.0.1:${port}`, "portal.invalid").replaceAll(account.username, "USER").replaceAll(account.password, "WORD");

  const { initDB } = await import("../../../src/db");
  await initDB();
  const Hapi = await import("@hapi/hapi");
  const { serverConfig, initialConfig } = await import("../../../src/config/server");
  const { saveSetting } = await import("../../../src/config/settings");
  const { setActiveSlot } = await import("../../../src/config/profileSlots");
  const { serverManager } = await import("../../../src/serverManager");
  const { stalkerApi } = await import("../../../src/providers/stalker");
  const { movieRoutes } = await import("../../../src/routes/stalkerV2/movies");
  const { downloadRoutes } = await import("../../../src/routes/stalkerV2/downloads");
  const { registerProviderDoor } = await import("../../../src/infra/providerDoor");
  const { registerSecurityHeaders } = await import("../../../src/infra/webApp");
  const { registerHttpCaching } = await import("../../../src/infra/httpCaching");
  const { startPortalHealth, iptvHealth } = await import("../../../src/services/portalHealth");
  const { sealCmd } = await import("../../../src/infra/sealedCmd");
  const { createJWT } = await import("../../../src/auth/jwt");
  const tokens = await import("../../../src/services/StreamTokens");
  const { xtreamCache } = await import("../../../src/services/xtreamCache");
  const { ConfigProfile } = await import("../../../src/models/ConfigProfile");
  const { ContentMeta } = await import("../../../src/models/ContentMeta");
  const { Genre } = await import("../../../src/models/Genre");
  const { GenreOverride } = await import("../../../src/models/GenreOverride");
  const { XtreamCache } = await import("../../../src/models/XtreamCache");
  const { ContentCache } = await import("../../../src/models/ContentCache");
  const db = XtreamCache.sequelize!;

  // A title is looked up in the database, as on a server that holds the catalog on demand.
  await saveSetting("catalogSnapshot", true);
  await saveSetting("catalogHold", "onDemand");
  await ConfigProfile.create({ id: 3, name: "Home", config: {}, isActive: true, isEnabled: true } as any);

  Object.assign(initialConfig, { providerType: "m3u", m3uUrl: `http://127.0.0.1:${port}/list.m3u`, xmltvUrl: "" });
  serverManager.initProvider();
  const provider = () => serverManager.getProvider();
  const film0: any = (await provider().getMovies({ category: "*", page: 1 })).js.data[0];
  const show: any = (await provider().getSeries({ category: "*", page: 1 })).js.data[0];
  const episode: any = (await provider().getSeries({ category: "*", page: 1, movieId: show.id, seasonId: 1 as any })).js.data[1];
  const m3u = { movie: String(film0.id), episode: String(episode.id) };

  // Category 10 is shown, 11 hidden, 12 has no list, 13 is no longer there.
  for (const id of ["10", "11", "12"]) await Genre.create({ id: id === "10" ? "3_movie_10" : `movie_${id}`, title: `Category ${id}`, number: 1, alias: "", censored: 0, type: "movie", profileId: 3 } as any);
  await GenreOverride.bulkCreate([{ genre_key: "p3:movie_11", hidden: true }, { genre_key: "movie_10", hidden: true }, { genre_key: "p3:movie_10", hidden: false }] as any);
  const listed: any[] = [];
  const row = (id: number | string, cat: string) => ContentMeta.create({ id: `movie_${id}`, type: "movie", name: "x", portalCategoryId: cat } as any);
  for (const id of [...[0, 1, 2].map((slot) => slot * SPAN + 5001), Number(m3u.movie), SPAN + Number(m3u.movie)]) {
    listed.push({ stream_id: id % 2 ? id : String(id), name: "The Listed Film", genres_str: "Action, Thriller", extra: [{ stream_id: 5005 }] });
    await row(id, "10");
    await row(id + 1, "11");
  }
  listed.push({ stream_id: "5005", name: "No Genre", genres_str: "" }, { stream_id: 5006, name: 300 });
  for (const [id, cat] of [[5005, "10"], [5006, "10"], [5007, "12"], [5008, "13"]] as const) await row(id, cat);
  await xtreamCache.set("vod_streams_10", listed);
  await xtreamCache.set("vod_streams_11", [{ stream_id: 5002, name: "Hidden" }]);
  // Film 5001 was opened: its details name its files, one by a command and one by a sealed address.
  const files = [{ id: "7", cmd: "/media/file_7.mpg" }, { id: 9, cmd: sealCmd("http://cdn.invalid/9.mkv") }, { id: "5001", cmd: null }];
  await ContentCache.create({ profileId: 3, cacheKey: "movie-detail-v2:5001:0:1", response: { origin: "http://tv.example.invalid", whole: true, response: { data: files } }, expiresAt: new Date(0) } as any);
  await ContentCache.create({ profileId: 3, cacheKey: "movie-detail-v2:50011:0:1", response: { response: { data: [{ id: "8" }] } }, expiresAt: new Date(0) } as any);
  await db.query("INSERT INTO episode_index (episodeId, seriesId, episode) VALUES (903, 31, 3)");

  const server = Hapi.server({ routes: serverConfig.routes });
  server.route([...movieRoutes.filter((r) => r.path === "/api/v2/movie-link"), ...downloadRoutes.filter((r) => r.path === "/api/v2/download-link")]);
  registerProviderDoor(server);
  registerHttpCaching(server);
  registerSecurityHeaders(server);

  /** The provider as at the start: no session, nothing kept, the breaker closed. */
  const start = async (c: Case) => {
    setActiveSlot(c.slot ?? 0);
    Object.assign(initialConfig, { providerType: c.provider ?? "stalker", hostname: "127.0.0.1", port, https: false, contextPath: "stalker_portal", ...account });
    // The portal's session is kept over a restart: what is stored of it goes too.
    await db.query("DELETE FROM tokens");
    await db.query("DELETE FROM system_config WHERE key = 'stalker_session'");
    serverManager.initProvider();
    await new Promise((r) => later(r, 5));
    (stalkerApi as any).cache.flushAll();
    (stalkerApi as any).lastKnown = null;
    (stalkerApi as any).breaker.recordSuccess();
    pages = [...(c.pages ?? [])];
    asked = [];
  };

  const goOffline = async () => {
    let check = () => {};
    (globalThis as any).setInterval = (fn: any) => { check = fn; return every(() => undefined, 1e9).unref(); };
    Object.assign(initialConfig, { providerType: "stalker", hostname: "127.0.0.1", port: 1 });
    // It looks only when the portal was quiet for minutes: each look is ten minutes after the last.
    const now = Date.now;
    let ahead = 0;
    Date.now = () => now() + ahead;
    ahead += 600_000;
    startPortalHealth();
    globalThis.setInterval = every;
    for (let i = 0; i < 20 && iptvHealth().iptv === "online"; i++) { await new Promise((r) => later(r, 50)); ahead += 600_000; check(); }
    Date.now = now;
    if (iptvHealth().iptv !== "offline") throw new Error("the portal is still online");
  };

  const out: string[] = [];
  const HOME = "192.168.1.20", AWAY = "203.0.113.9";
  let answered = 0, left = 0;
  for (const c of cases(m3u)) {
    if (c.offline && iptvHealth().iptv === "online") await goOffline();
    const route = c.route ?? "movie-link";
    const cmd = c.cmd !== undefined && c.seal ? String(sealCmd(c.cmd)) : c.cmd;
    if (c.seal && !cmd!.startsWith("sealed:")) throw new Error(`${c.name}: not sealed`);
    const url = `/api/v2/${route}?${c.query}${cmd === undefined ? "" : `&cmd=${E(cmd)}`}`;
    const viewer = c.viewer ?? { userId: 12, email: "viewer@example.org" };
    const about = { name: `${route}: ${c.name}`, url: named(url), viewer, ...(c.offline ? { offline: true } : {}) };
    if (c.left) { left++; out.push(JSON.stringify({ ...about, left: c.left })); continue; }

    await start(c);
    const got = await server.inject({ url, headers: { authorization: `Bearer ${createJWT(viewer)}` } });
    const portal = asked.map(named);
    const minted = /\?t=([0-9a-f]{32})/.exec(got.payload)?.[1];
    let token: object | undefined;
    if (minted) {
      const { createdAt, lastSeen, firstIp, attemptId, ...held } = tokens.heldToken(minted)!;
      // Half a character in Node's own link (Rust makes none there): the replay could not read it.
      token = { ...held, resource: (held as any).resource.toWellFormed(), ownAttempt: attemptId === minted };
      // It belongs to the network that uses it first.
      const usable = (ip: string) => tokens.resolveStreamTokenFor({ info: { remoteAddress: ip }, headers: {}, app: {} }, minted) !== null;
      const uses = answered % 2 ? [HOME, AWAY, HOME] : [AWAY, HOME, AWAY];
      Object.assign(token, { uses: uses.map((ip) => [ip, usable(ip)]) });
    }

    // Whoever is not signed in gets no link, and no address. The front door refuses them first.
    if (minted) {
      await start(c);
      const nobody = await server.inject({ url });
      if (nobody.statusCode !== 401 || /invalid|127\.0/.test(nobody.payload)) throw new Error(`${about.name}: answered nobody`);
    }

    let door: object | undefined;
    if (route === "movie-link" && !c.offline) {
      const q = new URLSearchParams(c.query);
      const series = q.get("series") ?? "";
      const opened = c.cmd?.startsWith("sealed:") ? "" : c.cmd;
      const op = ["", "0", "false"].includes(series) ? "movie_link" : "series_link";
      const args = { series, id: q.get("id") ?? "", download: 0, ...(opened ? { cmd: opened } : {}) };
      await start(c);
      const said = await server.inject({ method: "POST", url: "/__front/provider", payload: { op, args }, headers: { "x-portalcast-call": FRONT } });
      if (said.statusCode !== 200) throw new Error(`${about.name}: the door said ${said.statusCode}`);
      if (JSON.stringify(asked.map(named)) !== JSON.stringify(portal)) throw new Error(`${about.name}: the door asked the portal\n${asked.join("\n")}\ninstead of\n${portal.join("\n")}`);
      door = { op, args, answer: named(said.payload) };
    } else if (portal.length) throw new Error(`${about.name}: the portal was asked`);

    answered++;
    const line = { ...about, ...(door ? { door } : {}), portal, status: got.statusCode, body: named(got.payload).replaceAll(minted ?? "TOKEN", "TOKEN"), ...(token ? { token } : {}), ...(c.rust ? { rust: c.rust } : {}) };
    out.push(named(JSON.stringify(line)));
  }

  const rows = async (table: string, columns: string) => (await db.query(`SELECT ${columns} FROM ${table}`))[0];
  const tables = {
    config_profiles: await rows("config_profiles", "id, name, isActive"),
    content_meta: await rows("content_meta", "id, type, portalCategoryId"),
    genres: await rows("genres", "id, type, profileId"),
    genre_overrides: await rows("genre_overrides", "genre_key, hidden"),
    xtream_cache: await rows("xtream_cache", "key, value"),
    content_cache: await rows("content_cache", "cacheKey, profileId, response"),
    episode_index: await rows("episode_index", "episodeId, seriesId, episode"),
  };
  fs.writeFileSync(path.join(here, "play-link.json"), `{"sealedWith":${JSON.stringify(SECRET)},\n"tables":${JSON.stringify(tables)},\n"cases":[\n${out.join(",\n")}\n]}\n`);
  console.log(`${answered} answered, ${left} left to Node`);
  process.exit(0);
}

main().catch((e) => { console.error(e); process.exit(1); });
