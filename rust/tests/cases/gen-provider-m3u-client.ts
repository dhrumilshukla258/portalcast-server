// Writes rust/tests/cases/provider-m3u-client.json: what the M3U client downloads, when, and what it answers,
// for rust/crates/provider/src/provider_m3u.rs. The REAL providers/m3u/provider.ts and profileIds.ts, on a clock of our own,
// with files from this process in place of the network.
//
// A sequence is steps in turn: `pass` lets time go by first, `pages` changes what the addresses give from then
// on ({status, text | b64, cut}; one that is not there: nobody answers). `asked`: the downloads of the step,
// the ones in the background too. `got`: the answer's text, or how it failed (as src/infra/providerDoor.ts
// tells it). `wire`: one download as it is on a real socket of this machine.
//
// Every name and address here is invented. Run: node scripts/in-temp.mjs rust/tests/cases/gen-provider-m3u-client.ts
import crypto from "crypto";
import fs from "fs";
import http from "http";
import os from "os";
import path from "path";
import { Readable } from "stream";
import zlib from "zlib";
import { START } from "./provider-stand-in"; // and with it: nothing leaves this machine

const folder = fs.mkdtempSync(path.join(os.tmpdir(), "pc-gen-provider-m3u-"));
process.env.SQLITE_DB_PATH = folder;
process.env.JWT_SECRET = crypto.randomBytes(24).toString("hex");
process.env.LOG_LEVEL = "silent";
for (const name of ["PORTALCAST_FRONT_TOKEN", "HTTP_PROXY", "HTTPS_PROXY", "ALL_PROXY", "http_proxy", "https_proxy", "all_proxy"]) delete process.env[name];
const here = path.dirname(new URL(import.meta.url).pathname.replace(/^\/([A-Za-z]:)/, "$1"));

const HOUR = 3600_000, DAY = 24 * HOUR;
interface Page { status?: number; text?: string; b64?: string; cut?: boolean }
interface Step { op: string; args?: any; pass?: number; pages?: Record<string, Page | null> }
interface Sequence { name: string; profile?: Record<string, string>; slot?: number; pages?: Record<string, Page>; steps: Step[] }

const LIST = "http://lists.invalid/get.php?u=ann", GUIDE = "http://guide.invalid/all.xml", OWN = "http://other.invalid/own.xml.gz";
const entry = (about: string, url: string) => `#EXTINF:-1 ${about}\n${url}\n`;
const PLAYLIST = `#EXTM3U url-tvg="${GUIDE}"\n`
  + entry(`tvg-id="one.uk" tvg-logo="http://img.invalid/1.png" group-title="News",One`, "http://tv.invalid/live/ann/1.ts")
  + entry(`tvg-id="gone" tvg-name="Two HD" group-title="Sport",Two`, "http://tv.invalid/live/ann/2.ts")
  + entry(`group-title="News",THREE`, "http://tv.invalid/live/ann/3.ts")
  + entry(`group-title="News",No guide "x" \\ y`, "http://tv.invalid/live/ann/4.ts")
  + ["Zebra", "apple", "Éclair", "Apple", "zebra 2", "10 Films", "2 Films"].map((n, i) => entry(`tvg-logo="http://img.invalid/f${i}.jpg" group-title="${i % 3 ? "Action" : "Drama"}",${n}`, `http://tv.invalid/movie/ann/${i}.mkv`)).join("")
  + Array.from({ length: 16 }, (_, i) => entry(`group-title="More",Film ${String.fromCharCode(112 - i)}`, `http://tv.invalid/movie/ann/m${i}.mp4`)).join("")
  + [["The Show", 1, 1], ["The Show", 1, 2], ["The Show", 10, 1], ["The Show", 2, 1], ["another", 1, 1]].map(([n, s, e], i) => entry(`${i === 1 ? "" : `tvg-logo="http://img.invalid/s${i}.jpg" `}group-title="Series",${n} S${String(s).padStart(2, "0")}E${String(e).padStart(2, "0")}`, `http://tv.invalid/series/ann/${i}.mkv`)).join("")
  + Array.from({ length: 17 }, (_, i) => entry(`group-title="Long",Long One S01E${i + 1}`, `http://tv.invalid/series/ann/l${i}.mkv`)).join("");
const time = (at: number) => new Date(at).toISOString().replace(/[-:T]/g, "").slice(0, 14) + " +0000";
const guideAt = (at: number, word = "") => `<tv><channel id="two.uk"><display-name>Two HD</display-name></channel><channel id="three"><display-name>three</display-name></channel><channel id="empty"><display-name>One</display-name></channel>`
  + ["one.uk", "two.uk", "three"].map((id) => [0, 1].map((h) => `<programme start="${time(at + h * HOUR)}" stop="${time(at + (h + 1) * HOUR)}" channel="${id}"><title>${word}${id} &amp; ${h}</title></programme>`).join("\n")).join("\n") + "</tv>";
const gz = (text: string): Page => ({ b64: zlib.gzipSync(text).toString("base64") });
const HTML: Page = { text: "<html><body>busy</body></html>" };

const S = (op: string, args?: any, more: Partial<Step> = {}): Step => ({ op, ...(args ? { args } : {}), ...more });
/** The id Node gives the entry with this address, or the group with this title. */
let ids: Record<string, string> = {};
const usual = { [LIST]: { text: PLAYLIST }, [GUIDE]: { text: guideAt(START) }, [OWN]: gz(guideAt(START, "own ")) };
const sequences: (() => Sequence)[] = [];
const add = (name: string, make: () => Omit<Sequence, "name">) => sequences.push(() => ({ name, ...make() }));
const everything = (): Step[] => {
  const [film, show, episode, channel] = [ids.film, ids.show, ids.episode, ids.channel];
  return [
    S("channel_groups"), S("channels"), S("movie_groups"), S("series_groups"), S("token"), S("expiry"), S("file"),
    S("channel_link", { cmd: "http://tv.invalid/live/ann/1.ts" }), S("vod_link", { cmd: 'a "b"' }),
    S("movies", {}), S("movies", { page: 2 }), S("movies", { page: "3" }), S("movies", { page: "x" }), S("movies", { page: -1 }), S("movies", { page: 1.5 }), S("movies", { page: "" }),
    S("movies", { category: "*", page: 1, sort: "alphabetic" }), S("movies", { sort: "NAME", page: 2 }), S("movies", { sort: "added" }), S("movies", { category: ids.action }), S("movies", { category: ids.action, sort: "name" }),
    S("movies", { category: ids.drama, search: "FILMS" }), S("movies", { search: "é" }), S("movies", { search: "nothing like it" }), S("movies", { search: "" }), S("movies", { search: "film", sort: "name", page: 2 }),
    S("movies", { category: "0" }), S("movies", { category: 0 }), S("movies", { category: "7" }), S("movies", { category: "007" }), S("movies", { category: Number(ids.action) }),
    S("movies", { movieId: film }), S("movies", { movieId: Number(film) }), S("movies", { movieId: "0" }), S("movies", { movieId: "none" }), S("movies", { movieId: show, episodeId: episode }), S("movies", { movieId: show, episodeId: "5" }), S("movies", { movieId: show, seasonId: 1, episodeId: Number(episode) }),
    S("series", {}), S("series", { sort: "name" }), S("series", { search: "SHOW" }), S("series", { category: ids.series }), S("series", { category: ids.action }), S("series", { page: 2 }),
    S("series", { movieId: show }), S("series", { movieId: Number(show) }), S("series", { movieId: "5" }), S("series", { movieId: show, seasonId: 1 }), S("series", { movieId: show, seasonId: "10" }), S("series", { movieId: show, seasonId: "3" }), S("series", { movieId: show, seasonId: "x" }), S("series", { movieId: "5", seasonId: 1 }),
    S("series", { movieId: ids.long, seasonId: 1 }), S("series", { movieId: ids.long, seasonId: 1, page: 2, search: "no", sort: "name" }),
    S("movie_link", { id: Number(film), series: "0", download: 0 }), S("movie_link", { id: 5, series: "0", download: 0 }), S("series_link", { id: Number(episode), series: "1", download: 0 }), S("series_link", { id: 5, series: "1", download: 0 }),
    S("epg", { id: channel }), S("epg", { id: ids.two }), S("epg", { id: ids.three }), S("epg", { id: ids.none }), S("epg", { id: "5" }),
    S("idle", { ms: 1000 }), S("idle", { ms: 1000 }, { pass: 2000 }),
  ];
};
add("all there is to ask", () => ({ pages: usual, steps: everything() }));
add("the same in an id range of its own", () => ({ slot: 2, pages: usual, steps: everything() }));
add("kept over a restart, and a day old", () => ({
  pages: usual, steps: [
    S("idle", { ms: 5 }), S("together", { ops: ["channel_groups", "movie_groups", "channels"] }), S("restart"), S("channel_groups"), S("epg", { id: ids.channel }), S("channel_groups", undefined, { pass: DAY - 1000 }),
    S("channel_groups", undefined, { pass: 2000 }), S("channel_groups"), S("hour", undefined, { pass: HOUR }), S("hour", undefined, { pass: DAY }), S("restart"), S("restart", undefined, { pass: 2 * DAY }), S("channel_groups"),
  ],
}));
add("a new playlist after a day; then none for a while", () => ({
  pages: usual, steps: [
    S("channel_groups"), S("channel_groups", undefined, { pass: DAY + 1000, pages: { [LIST]: { text: `#EXTM3U\n${entry(`group-title="Only",Only`, "http://tv.invalid/live/ann/9.ts")}` } } }), S("channels"),
    S("channels", undefined, { pass: DAY + 1000, pages: { [LIST]: { status: 503 } } }), S("channels"), S("hour"), S("channels", undefined, { pass: 30_000 }), S("channels", undefined, { pass: 31_000 }), S("channels", undefined, { pass: 60_000 }), S("channels", undefined, { pass: 60_000 }), S("file"),
    S("channels", undefined, { pass: 120_000, pages: { [LIST]: { text: PLAYLIST } } }), S("channel_groups"),
  ],
}));
for (const [name, page] of [["404", { status: 404 }], ["403", { status: 403, text: "no" }], ["500", { status: 500 }], ["nobody there", null], ["a page", HTML], ["nothing in it", { text: "" }], ["a name and no list", { text: "#EXTM3U\n" }], ["cut", { text: PLAYLIST, cut: true }], ["one byte", { text: "#" }]] as [string, Page | null][]) {
  add(`no playlist: ${name}`, () => ({
    pages: { ...usual, [LIST]: page as any }, steps: [
      S("channels"), S("channels"), S("movies", {}), S("epg", { id: ids.channel }), S("channel_link", { cmd: "x" }), S("hour"), S("channels", undefined, { pass: 29_000 }), S("channels", undefined, { pass: 2000 }), S("channels", undefined, { pass: 31_000 }), S("clear"), S("channels"),
      S("channels", undefined, { pass: 30_000, pages: { [LIST]: { text: PLAYLIST } } }), S("channels", undefined, { pass: 1000 }), S("clear"), S("channel_groups"), S("restart"), S("channel_groups"),
    ],
  }));
}
for (const [name, page] of [["404", { status: 404 }], ["500", { status: 500 }], ["nobody there", null], ["cut", { text: guideAt(START), cut: true }], ["damaged gzip", { b64: Buffer.concat([zlib.gzipSync(guideAt(START)).subarray(0, 60), Buffer.alloc(300, 7)]).toString("base64") }], ["gzip cut short", { b64: zlib.gzipSync(guideAt(START)).subarray(0, -9).toString("base64") }]] as [string, Page | null][]) {
  add(`no guide: ${name}`, () => ({
    pages: { ...usual, [GUIDE]: page as any }, steps: [
      S("epg", { id: ids.channel }), S("epg", { id: ids.channel }), S("epg", { id: "5" }), S("channel_groups"), S("epg", { id: ids.channel }, { pass: 31_000 }), S("clear"),
      S("epg", { id: ids.channel }, { pages: { [GUIDE]: { text: guideAt(START) } } }), S("epg", { id: ids.two }), S("restart"), S("epg", { id: ids.two }),
    ],
  }));
}
add("the guide after six hours", () => ({
  pages: usual, steps: [
    S("epg", { id: ids.channel }), S("epg", { id: ids.channel }, { pass: 6 * HOUR - 1000, pages: { [GUIDE]: { text: guideAt(START + 6 * HOUR, "new ") } } }), S("epg", { id: ids.channel }, { pass: 1000 }),
    S("epg", { id: ids.channel }, { pass: 6 * HOUR, pages: { [GUIDE]: { status: 500 } } }), S("epg", { id: ids.channel }), S("epg", { id: ids.channel }, { pass: 31_000 }),
  ],
}));
add("a guide of the profile's own, packed", () => ({ profile: { xmltvUrl: ` ${OWN} ` }, pages: usual, steps: [S("epg", { id: ids.channel }), S("epg", { id: ids.two })] }));
add("a guide that is nothing: every channel has none", () => ({ pages: { ...usual, [GUIDE]: { text: "" } }, steps: [S("epg", { id: ids.channel }), S("epg", { id: ids.channel })] }));
add("a playlist that names no guide, packed", () => ({ pages: { [LIST]: gz(PLAYLIST.replace(/ url-tvg="[^"]*"/, "")) }, steps: [S("channel_groups"), S("epg", { id: ids.channel })] }));
add("a player's name of its own", () => ({ profile: { userAgent: "A Player/1.0" }, pages: usual, steps: [S("epg", { id: ids.channel })] }));
add("no link at all", () => ({ profile: { m3uUrl: "  " }, steps: [S("channels"), S("epg", { id: "5" }), S("hour"), S("movie_link", { id: 5, series: "0", download: 0 })] }));

async function main() {
  const { initialConfig } = await import("../../../src/config/server");
  const { httpClient } = await import("../../../src/streaming/httpClient");
  const { M3uProvider } = await import("../../../src/providers/m3u/provider");
  const { scopeProvider } = await import("../../../src/providers/profileIds");
  const { isProviderDown } = await import("../../../src/streaming/providerDown");
  const saved = path.join(folder, "m3u");
  const profileOf = (sequence: { profile?: Record<string, string> }) => ({ providerType: "m3u", m3uUrl: LIST, xmltvUrl: "", userAgent: "", ...sequence.profile });
  const immediate = setImmediate, soon = () => new Promise<void>((r) => immediate(r));

  // One download over a real socket, with an account in the address.
  let head: string[] = [];
  const server = http.createServer((req, res) => { head = req.rawHeaders; res.end(PLAYLIST); });
  await new Promise<void>((r) => server.listen(0, "127.0.0.1", r));
  const port = (server.address() as any).port;
  const word = "a word";
  Object.assign(initialConfig, profileOf({ profile: { m3uUrl: `http://ann:${encodeURIComponent(word)}%40@127.0.0.1:${port}/list.m3u` } }));
  const one: any = new M3uProvider();
  await one.getChannelGroups();
  one.close();
  server.close();
  fs.rmSync(saved, { recursive: true, force: true });
  const wire = { link: `http://ann:${encodeURIComponent(word)}%40@lists.invalid/list.m3u`, headers: Array.from({ length: head.length / 2 }, (_, i) => [head[2 * i], head[2 * i + 1]]).filter(([name]) => ["accept", "user-agent", "authorization"].includes(name.toLowerCase())).sort() };

  // From here on time passes in steps only.
  let now = START;
  Date.now = () => now;
  performance.now = () => now - START;
  let hourly: (() => void)[] = [];
  const nothing = { unref() { return this; }, ref() { return this; } };
  (globalThis as any).setInterval = (run: () => void, ms: number) => { if (ms === HOUR) hourly.push(run); return nothing; };
  (globalThis as any).setTimeout = () => ({ refresh: () => undefined });
  (globalThis as any).clearTimeout = () => undefined;
  (globalThis as any).clearInterval = () => undefined;
  let pages: Record<string, Page | null> = {};
  let asked: string[] = [], agents = new Set<string>();
  httpClient.defaults.adapter = (async (config: any) => {
    asked.push(config.url);
    agents.add(`${config.headers.get("User-Agent")} ${config.headers.get("Accept")}`);
    const page = pages[config.url];
    if (!page) throw Object.assign(new Error("connect ECONNREFUSED"), { code: "ECONNREFUSED", isAxiosError: true, config });
    const body = page.b64 ? Buffer.from(page.b64, "base64") : Buffer.from(page.text ?? "");
    async function* pieces() {
      const end = page!.cut ? Math.floor(body.length / 2) : body.length;
      for (let at = 0; at < end; at += 1000) yield body.subarray(at, Math.min(end, at + 1000));
      if (page!.cut) throw Object.assign(new Error("aborted"), { code: "ECONNRESET" });
    }
    return { status: page.status ?? 200, statusText: "", headers: {}, config, request: {}, data: Readable.from(pieces(), { objectMode: false }) };
  }) as any;

  // The ids the questions need, from the library itself.
  Object.assign(initialConfig, profileOf({}));
  pages = usual;
  const first: any = new M3uProvider();
  const library = await first.lib();
  const of = (list: any[], name: string, by = "name") => String(list.find((x) => x[by] === name).id);
  const plain: Record<string, string> = {
    channel: of(library.channels, "One"), two: of(library.channels, "Two"), three: of(library.channels, "THREE"), none: String(library.channels[3].id), film: of(library.movies, "Éclair"), show: of(library.shows, "The Show"), long: of(library.shows, "Long One"),
    episode: String(library.shows.find((s: any) => s.name === "The Show").seasons[1][1].id), action: of(library.movieGroups, "Action", "title"), drama: of(library.movieGroups, "Drama", "title"), series: of(library.seriesGroups, "Series", "title"),
  };

  const out: string[] = [];
  let count = 0;
  for (const make of sequences) {
    ids = plain;
    const slot = make().slot ?? 0;
    ids = Object.fromEntries(Object.entries(plain).map(([name, id]) => [name, String(slot * 2 ** 48 + Number(id))]));
    const sequence = make();
    now = START;
    pages = { ...sequence.pages };
    fs.rmSync(saved, { recursive: true, force: true });
    hourly = []; agents = new Set();
    Object.assign(initialConfig, profileOf(sequence));
    let inner: any, provider: any;
    const start = () => { inner?.close(); hourly = []; inner = new M3uProvider(); provider = scopeProvider(inner, slot); };
    start();
    const run = (op: string, a: any = {}): Promise<unknown> | unknown => {
      switch (op) {
        case "channel_groups": return provider.getChannelGroups();
        case "channels": return provider.getChannels();
        case "movie_groups": return provider.getMoviesGroups();
        case "series_groups": return provider.getSeriesGroups();
        case "channel_link": return provider.getChannelLink(a.cmd);
        case "vod_link": return provider.getVodLinkByCmd(a.cmd);
        case "epg": return provider.getEPG(a.id);
        case "movies": return provider.getMovies(a);
        case "series": return provider.getSeries(a);
        case "movie_link": return provider.getMovieLink(a);
        case "series_link": return provider.getSeriesLink(a);
        case "token": return provider.getToken(false);
        case "expiry": return provider.getExpiry();
        case "idle": return provider.isIdle(a.ms);
        case "clear": provider.clearCache(); return null;
        case "restart": start(); return null;
        case "hour": for (const look of hourly) look(); return null;
        case "file": return JSON.parse(fs.readFileSync(path.join(saved, fs.readdirSync(saved).find((f) => f.endsWith(".json"))!), "utf8"));
        case "together": return Promise.all(a.ops.map((op: string) => run(op)));
        default: throw new Error(op);
      }
    };
    const steps: string[] = [];
    for (const step of sequence.steps) {
      now += step.pass ?? 0;
      Object.assign(pages, step.pages);
      asked = [];
      let got: any;
      try {
        got = { ok: JSON.stringify(await run(step.op, step.args)) };
      } catch (err: any) {
        got = isProviderDown(err) ? { down: true } : { failed: err.response?.status ?? null, paused: Boolean(err.signInPaused) };
      }
      while (inner.loading || inner.guideLoading) await soon();
      steps.push(JSON.stringify({ ...step, asked, got }));
      count++;
    }
    inner.close();
    const { name, profile = {}, pages: begin = {} } = sequence;
    out.push(`{"name":${JSON.stringify(name)},"slot":${slot},"profile":${JSON.stringify(profile)},"agents":${JSON.stringify([...agents])},"pages":${JSON.stringify(begin)},"steps":[\n${steps.join(",\n")}]}`);
  }
  const file = path.join(here, "provider-m3u-client.json");
  fs.writeFileSync(file, `{"wire":${JSON.stringify(wire)},\n"sequences":[\n${out.join(",\n")}]}\n`);
  fs.rmSync(folder, { recursive: true, force: true });
  console.log(`${sequences.length} sequences, ${count} steps, ${Math.round(fs.statSync(file).size / 1024)} KB`);
}

main().then(() => process.exit(0), (e) => { console.error(e); process.exit(1); });
