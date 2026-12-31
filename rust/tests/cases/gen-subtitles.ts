// Writes rust/tests/cases/subtitles.json: what is inside a film and the subtitle routes as Node's own
// routes answer them, for rust/crates/media/src/subtitles.rs (GET /api/media/info and /subtitle, GET
// /api/v2/subtitles/search and /download, POST /api/v2/subtitles/kept), one after another on one
// database, the route gate in front.
//
// One stand-in on this machine is every subtitle site, the provider and Jellyfin: it answers from the
// case's `pages` by host and path (with the query when there is a page for it). ffprobe and ffmpeg are
// stand-in-ffmpeg.mjs, which does what the first line of the file it reads says. Nothing leaves this machine.
//
// A case holds what was asked and answered; `asked`: what the sites and Jellyfin were asked, by name;
// `films`: how often the provider was asked, and `held`: how many of those at once at most (Rust: never
// more); `files` and `choices`: the two tables, when they changed. `left`: Rust leaves it to Node, for this reason
// (not asked here). `rust`: where Rust answers differently on purpose, and why. `together`: asked by so many
// at once. `leaves`: the app leaves after the first bytes. The server's keys and Jellyfin stay as a case sets them.
// A page or an answer that comes often is written once: `pages` by name, `texts` by number.
// What is encrypted is in the clear after `open:`. Keys are plain words, secrets made anew by each run.
// Run: node scripts/in-temp.mjs rust/tests/cases/gen-subtitles.ts
import assert from "node:assert/strict";
import crypto from "node:crypto";
import dns from "node:dns";
import fs from "node:fs";
import http from "node:http";
import module, { createRequire } from "node:module";
import os from "node:os";
import path from "node:path";
import zlib from "node:zlib";
import { fileURLToPath } from "node:url";
import { promisify } from "node:util";
import type { AddressInfo } from "node:net";
import { strToU8, zipSync } from "fflate";

const here = path.dirname(fileURLToPath(import.meta.url));
const words = (n: number) => Array.from({ length: n }, () => ["amber", "birch", "cedar", "delta", "ember", "fjord", "grove", "heron"][crypto.randomInt(8)]).join(" ");
const SECRET = words(16);
const TMP = fs.mkdtempSync(path.join(os.tmpdir(), "pc-gen-subtitles-"));
const LIB = path.join(TMP, "tree");
process.env.SQLITE_DB_PATH = TMP;
process.env.JWT_SECRET = SECRET;
process.env.LOG_LEVEL = "fatal";
for (const name of ["OPENSUBTITLES_API_KEY", "SUBDL_API_KEY", "JELLYFIN_URL", "JELLYFIN_API_KEY", "TRUSTED_PROXIES", "PORTALCAST_FRONT_TOKEN", "PORTALCAST_CONTROL_SOCKET", "PORTALCAST_CONTROL_PORT", "HTTP_PROXY", "HTTPS_PROXY", "ALL_PROXY", "http_proxy", "https_proxy", "all_proxy", "HOME_NETWORK_STREAMS"]) delete process.env[name];

// ---- the programs, and names -------------------------------------------------------------------
const cp = createRequire(import.meta.url)("node:child_process");
const { spawn: realSpawn, execFile: realExecFile } = cp;
let missing = false;
const children = new Set<any>();
const standIn = (name: string, args: string[]): [string, string[]] => missing ? ["no-such-program-here", args] : [process.execPath, [path.join(here, "stand-in-ffmpeg.mjs"), name, ...args]];
cp.spawn = (name: string, args: string[], options: any) => {
  const child = realSpawn(...standIn(name, args), options);
  children.add(child);
  child.on("exit", () => children.delete(child));
  return child;
};
cp.execFile = Object.assign(() => { throw new Error("not this way"); }, {
  [promisify.custom]: (name: string, args: string[], options: any) => new Promise((done, failed) => realExecFile(...standIn(name, args), options, (e: any, stdout: string, stderr: string) => (e ? failed(e) : done({ stdout, stderr })))),
});
module.syncBuiltinESMExports();
const lookup = dns.lookup;
(dns as any).lookup = (name: string, options: any, callback: any) => {
  if (typeof options === "function") { callback = options; options = {}; }
  if (!name.endsWith(".invalid")) return (lookup as any)(name, options, callback);
  if (name === "nowhere.invalid") return callback(Object.assign(new Error("no such name"), { code: "ENOTFOUND" }));
  if (options?.all) callback(null, [{ address: "127.0.0.1", family: 4 }]); else callback(null, "127.0.0.1", 4);
};
module.syncBuiltinESMExports();

// ---- pages ------------------------------------------------------------------------------------
interface Page { status?: number; headers?: Record<string, string>; text?: string; b64?: string; n?: number; pad?: number; ranges?: boolean; gzip?: boolean; wait?: number; frame?: "none" | "open" }
type Pages = Record<string, Page>;
const js = (o: unknown) => JSON.stringify(o);
const json = (o: unknown, more: Page = {}): Page => ({ headers: { "content-type": "application/json" }, text: js(o), ...more });
const bodyOf = (p: Page) => {
  const body = p.text !== undefined ? Buffer.from(p.text) : p.b64 !== undefined ? Buffer.from(p.b64, "base64") : Buffer.from(Array.from({ length: p.n ?? 0 }, (_, i) => i % 251));
  return p.pad ? Buffer.concat([body, Buffer.alloc(Math.max(0, p.pad - body.length), 32)]) : body;
};
const FILM = "http://provider.invalid/movie/";
const film = (name: string, script: unknown, more: Page = {}): Pages => ({ [`provider.invalid/movie/${name}`]: { headers: { "content-type": "video/x-matroska" }, text: `${typeof script === "string" ? script : js(script)}\n`, pad: 3000, ranges: true, ...more } });

interface Case {
  name: string; method?: string; path: string; query?: string; user?: number; headers?: Record<string, string>; body?: string; type?: string;
  /** The stream playing: `t` is its token. */
  play?: { resource: string; meta?: object; how?: "foreign" | "ended" | "unknown" | "odd" | "twice"; label?: string };
  pages?: Pages; keys?: { openSubtitlesKey?: string; subdlKey?: string }; jf?: "up" | "off" | "down"; missing?: boolean;
  together?: number; leaves?: boolean; left?: string; rust?: { why: string; status?: number; text?: string }; inNode?: boolean;
}

// ---- what is inside a film --------------------------------------------------------------------
const stream = (index: number, codec_type: string, codec_name: string, tags?: object) => ({ index, codec_type, codec_name, ...(tags ? { tags } : {}) });
const PROBE = { streams: [stream(0, "video", "hevc"), stream(1, "audio", "eac3", { language: "eng", title: "Surround \"5.1\"" }), stream(2, "audio", "aac", { LANGUAGE: "hin" }), stream(3, "subtitle", "subrip", { language: "eng" }), stream(4, "subtitle", "ass", { language: "ger", title: "Schilder · é" }), stream(5, "attachment", "ttf")], format: { duration: "5400.123000", bit_rate: "1" } };
const VTT = "WEBVTT\n\n00:01.000 --> 00:02.500\nHello\n\n";
const TRACKS = { probe: PROBE, tracks: { 3: `${VTT}00:03.000 --> 00:04.000\nzwölf\n`, 4: VTT, 0: VTT } };
const I = (name: string, resource: string | null, more: Partial<Case> = {}): Case => ({ name: `info: ${name}`, path: "/api/media/info", ...(resource ? { play: { resource } } : {}), ...more });
const T = (name: string, resource: string | null, track: string | null, more: Partial<Case> = {}): Case => ({ name: `track: ${name}`, path: "/api/media/subtitle", ...(resource ? { play: { resource } } : {}), query: track === null ? "" : `track=${track}`, ...more });
const P = (name: string, probe: unknown, more: Partial<Case> = {}): Case => { const file = `${name.replace(/[^a-z]+/g, "-")}.mkv`; return I(name, FILM + file, { pages: film(file, { probe }), ...more }); };
const LIST = "a playlist names other addresses";
const infos: Case[] = [
  I("a film", `${FILM}a.mkv`, { pages: film("a.mkv", TRACKS) }), I("again, from memory", `${FILM}a.mkv`), I("more in the query", `${FILM}a.mkv`, { query: "url=aHR0cDovL2V2aWwuaW52YWxpZC94&x=1" }), I("the address in the query is not used", `${FILM}none.mkv`, { query: "url=http%3A%2F%2Fprovider.invalid%2Fmovie%2Fa.mkv" }), I("with an origin", `${FILM}a.mkv`, { headers: { origin: "https://app.example.org" } }),
  P("no tracks", { format: { duration: "12.5" } }), P("nothing at all", {}), P("no length", { streams: [stream(0, "video", "h264")], format: { duration: "N/A" } }), P("a length that is a number", { format: { duration: 61 } }), P("an empty length", { format: { duration: "" } }), P("a whole length", { format: { duration: "7200.000000" } }), P("a length with more behind", { format: { duration: " 12.250s" } }),
  P("two pictures", { streams: [stream(0, "video", "mjpeg"), stream(1, "video", "h264")] }), P("a picture without a codec", { streams: [{ index: 0, codec_type: "video" }, stream(1, "video", "vp9")] }), P("tags in other words", { streams: [stream(1, "subtitle", "srt", { language: "", LANGUAGE: "fre", title: "", TITLE: "", name: "Name" }), stream(2, "subtitle", "srt", { language: "", LANGUAGE: "", NAME: "N" }), { codec_type: "audio" }] }), P("streams is null", { streams: null, format: null }), P("streams is a word", { streams: "x" }),
  P("not json", "Input #0"), P("json cut short", js(PROBE).slice(0, -5)), I("too much said", `${FILM}much.mkv`, { pages: film("much.mkv", { much: 1024 * 1024 + 1 }) }), I("it says it failed", `${FILM}fails.mkv`, { pages: film("fails.mkv", { probe: PROBE, exit: 1 }) }), I("slow", `${FILM}slow.mkv`, { pages: film("slow.mkv", { ...TRACKS, wait: 500 }) }), I("the provider is slow", `${FILM}late.mkv`, { pages: film("late.mkv", TRACKS, { wait: 700 }) }), I("read from the end first", `${FILM}seek.mp4`, { pages: film("seek.mp4", { ...TRACKS, seek: 2000 }) }), I("no ranges there", `${FILM}plain.mkv`, { pages: film("plain.mkv", TRACKS, { ranges: false }) }),
  I("gone at the provider", `${FILM}gone.mkv`), I("refused by the provider", `${FILM}refused.mkv`, { pages: film("refused.mkv", TRACKS, { status: 403 }) }), I("asked again after a failure", `${FILM}gone.mkv`, { pages: film("gone.mkv", TRACKS) }), I("moved", `${FILM}moved.mkv`, { pages: { "provider.invalid/movie/moved.mkv": { status: 302, headers: { location: "/cdn/1.mkv?s=1" } }, "provider.invalid/cdn/1.mkv?s=1": film("x", TRACKS)["provider.invalid/movie/x"] } }), I("moved, and read twice", `${FILM}moved2.mkv`, { pages: { "provider.invalid/movie/moved2.mkv": { status: 301, headers: { location: "http://provider.invalid/cdn/2.mkv" } }, "provider.invalid/cdn/2.mkv": film("x", { ...TRACKS, seek: 1000 })["provider.invalid/movie/x"] } }),
  I("moved to this machine", `${FILM}self.mkv`, { pages: { "provider.invalid/movie/self.mkv": { status: 302, headers: { location: "http://self.invalid/x.mkv" } } } }), I("moved in circles", `${FILM}round.mkv`, { pages: { "provider.invalid/movie/round.mkv": { status: 302, headers: { location: "/movie/round.mkv" } } } }), I("a name without an address", "http://nowhere.invalid/a.mkv"), I("on this machine", "http://self.invalid/a.mkv"),
  I("three viewers at once", `${FILM}shared.mkv`, { together: 3, pages: film("shared.mkv", { ...TRACKS, wait: 300 }) }), I("three viewers at once, gone", `${FILM}gone4.mkv`, { together: 3, pages: { "provider.invalid/movie/gone4.mkv": { status: 404, wait: 300 } } }), I("no ffprobe", `${FILM}a2.mkv`, { missing: true, pages: film("a2.mkv", TRACKS) }), I("a playlist by its name", `${FILM}live.m3u8`, { pages: film("live.m3u8", TRACKS), rust: { why: LIST, status: 500, text: '{"error":"Probe failed"}' } }), I("a playlist inside", `${FILM}hidden.mkv`, { pages: film("hidden.mkv", "#EXTM3U\n#EXTINF:1,\nhttp://127.0.0.1/admin") }),
  I("no token", null), I("an empty token", null, { query: "t=" }), I("a token that is none", `${FILM}a.mkv`, { play: { resource: `${FILM}a.mkv`, how: "odd" } }), I("a foreign token", null, { play: { resource: `${FILM}a.mkv`, how: "foreign", meta: { kind: "movie" } } }), I("an ended token", null, { play: { resource: `${FILM}a.mkv`, how: "ended" } }), I("an unknown token", null, { play: { resource: `${FILM}a.mkv`, how: "unknown" }, left: "token" }), I("two tokens", null, { play: { resource: `${FILM}a.mkv`, how: "twice" }, left: "shape" }),
  I("a channel's command", "ffrt http://localhost/ch/1_"), I("another kind of address", "ftp://provider.invalid/a.mkv"), I("an account in the address", "http://nils:word@provider.invalid/a.mkv", { left: "account" }), I("a range", `${FILM}a.mkv`, { headers: { range: "bytes=0-9" }, left: "headers" }), I("a version", `${FILM}a.mkv`, { query: "v=1", left: "shape" }),
  I("of the library", "local:1"), I("of the library, again", "local:1"), I("of the library, forced and named", "local:2"), I("of the library, gone", "local:3"), I("of the library, marked missing", "local:4"), I("of the library, no row", "local:99"), I("of the library, out of its folders", "local:5"), I("of the library, no number", "local:x"), I("of the library, a playlist", "local:6"), I("of the library, an odd language", "local:7", { left: "language" }), I("of the library, a foreign token", null, { play: { resource: "local:1", how: "foreign" } }),
  I("Jellyfin's", "local:100"), I("Jellyfin's, nothing known", "local:101"), I("Jellyfin's, without it", "local:100", { jf: "off" }), I("Jellyfin's, a broken list", "local:102", { jf: "up", left: "odd_value" }),
];
const jid = (n: number) => n.toString(16).padStart(32, "0");
const JF = "jellyfin.invalid:8096";
const jfTrack = (n: number) => `${JF}/Videos/${jid(100)}/${jid(1100)}/Subtitles/${n}/0/Stream.vtt`;
const tracks: Case[] = [
  T("a track", `${FILM}a.mkv`, "3", { pages: film("a.mkv", TRACKS) }), T("another", `${FILM}a.mkv`, "4", { pages: film("a.mkv", TRACKS), headers: { origin: "https://app.example.org" } }), T("one that is not there", `${FILM}a.mkv`, "9", { pages: film("a.mkv", TRACKS) }), T("a number with more behind", `${FILM}a.mkv`, "%203abc", { pages: film("a.mkv", TRACKS) }), T("minus nothing", `${FILM}a.mkv`, "-0", { pages: film("a.mkv", TRACKS) }),
  ...["", "x", "-1", "65", "99999999999999999999", "."].map((n) => T(`bad number ${n || "none"}`, `${FILM}a.mkv`, n)), T("no number", `${FILM}a.mkv`, null), T("no token", null, "3"), T("a foreign token", null, "3", { play: { resource: `${FILM}a.mkv`, how: "foreign" } }), T("no file", "ffrt http://localhost/ch/1_", "3"), T("gone at the provider", `${FILM}gone2.mkv`, "3"), T("slow", `${FILM}a.mkv`, "3", { pages: film("a.mkv", { ...TRACKS, wait: 500 }) }),
  T("moved", `${FILM}moved.mkv`, "3", { pages: { "provider.invalid/movie/moved.mkv": { status: 302, headers: { location: "/cdn/1.mkv" } }, "provider.invalid/cdn/1.mkv": film("x", TRACKS)["provider.invalid/movie/x"] } }), T("two viewers", `${FILM}a.mkv`, "3", { together: 2, pages: film("a.mkv", TRACKS) }), T("the viewer leaves", `${FILM}long.mkv`, "3", { leaves: true, pages: film("long.mkv", { ...TRACKS, hang: true }, { frame: "open" }) }), T("no ffmpeg", `${FILM}a.mkv`, "3", { missing: true, pages: film("a.mkv", TRACKS), rust: { why: "Node breaks down", status: 500, text: "Failed" } }), T("a playlist", `${FILM}live.m3u8`, "3", { pages: film("live.m3u8", TRACKS), rust: { why: LIST, status: 500, text: "Failed" } }),
  T("of the library", "local:1", "3"), T("of the library, gone", "local:3", "3"), T("of the library, out of its folders", "local:5", "3"),
  T("Jellyfin's", "local:100", "3", { jf: "up", pages: { [jfTrack(3)]: { headers: { "content-type": "text/vtt" }, text: VTT } } }), T("Jellyfin's, gone there", "local:100", "4"), T("Jellyfin's, down", "local:100", "3", { jf: "down" }), T("Jellyfin's, not set up", "local:100", "3", { jf: "off" }), T("Jellyfin's, no ids", "local:103", "3", { jf: "up" }),
];

// ---- searching --------------------------------------------------------------------------------
const OWN = "own-key-".repeat(3), SERVER = "server-key-".repeat(2), SUB = "sub-key-".repeat(2), OWNSUB = "own-sub-".repeat(2), PASS = "pass word";
const OS = "api.opensubtitles.com/api/v1", DL = "api.subdl.com/api/v1/subtitles", GD = "api.gestdown.info";
const row = (id: number, release: string | null, downloads: unknown, more: object = {}, file: object | null = { file_id: id + 1000, file_name: `file ${id}.srt` }) => ({ id: String(id), attributes: { language: "en", release, download_count: downloads, files: file ? [file] : [], ...more } });
const found = json({ data: [row(1, "Amber.Tide.2019.1080p", 50), row(2, "Amber.Tide.WEB", 900), row(3, null, null), row(4, "", 50, { language: "" }), row(5, "None", 9999, {}, null), row(6, "Exact", 3, { moviehash_match: true }), row(7, "x", 50, { moviehash_match: false, language: null }, { file_id: 77 }), row(8, "é \"q\"   /", 12.5)] });
const sub = (name: string, more: object = {}) => ({ release_name: name, name: `n ${name}`, lang: "EN", url: `/subtitle/${name.replace(/\W/g, "-")}.zip?api_key=${SERVER}`, ...more });
const subs = json({ status: true, subtitles: [sub("Amber Tide BluRay"), sub("b", { url: "/subtitle/b.zip#x" }), sub("c", { url: "https://evil.invalid/subtitle/c.zip" }), sub("d", { url: null }), sub("e", { release_name: null, lang: undefined, language: "English" }), sub("f", { release_name: undefined, name: undefined, lang: null }), sub("g", { url: "/subtitle/a/../g.zip" })] });
const both: Pages = { [`${OS}/subtitles`]: found, [DL]: subs };
const show = (id: string, name: string) => ({ id, name });
const G1 = "a1b2c3d4e5", G2 = "b1b2c3d4e5", G3 = "c1b2c3d4e5";
const gd = (id: string, version: unknown, downloadCount: unknown, more: object = {}) => ({ subtitleId: id, version, completed: true, hearingImpaired: false, downloadCount, ...more });
const episodes = (language = "English", at = `${G1}/1/2`): Pages => ({ [`${GD}/subtitles/get/${at}/${language}`]: json({ episode: { show: "Harbour Lights" }, matchingSubtitles: [gd("s1s1s1s1s1", "WEB", 5), gd("s2s2s2s2s2", "HDTV", 50, { hearingImpaired: true }), gd("s3s3s3s3s3", "x", 99, { completed: false }), gd("short", "x", 99), gd("s4s4s4s4s4", null, "7")] }) });
const shows = (list: object[], title = "Harbour%20Lights"): Pages => ({ [`${GD}/shows/search/${title}`]: json({ shows: list }) });
const S = (name: string, query: string, more: Partial<Case> = {}): Case => ({ name: `search: ${name}`, path: "/api/v2/subtitles/search", query, user: 1, ...more });
const NONE = { openSubtitlesKey: "", subdlKey: "" }, ALL = { openSubtitlesKey: SERVER, subdlKey: SUB };
const movie = (resource: string, more: object = {}) => ({ resource, meta: { kind: "movie", itemType: "movie", itemId: "501", ...more } });
const searches: Case[] = [
  S("signed out", "title=Amber+Tide", { user: undefined }), S("no title", ""), S("an empty title", "title="), S("a title too long", `title=${"x".repeat(201)}`), S("the longest title", `title=${"y".repeat(200)}`, { keys: NONE }),
  ...["year=19999", "season=x", "episode=-1", "year=", "season=1.5"].map((q) => S(`bad ${q}`, `title=a&${q}`)), ...["lang=english", "lang=e", "lang=en-gbr", "lang=", "lang=%C3%A9n", "lang=e1"].map((q) => S(`bad ${q}`, `title=a&${q}`)),
  S("no keys", "title=Amber+Tide"), S("the server's keys", "title=Amber+Tide", { keys: ALL, pages: both }), S("again, from memory", "title=+AMBER+tide+"), S("everything given", "title=Amber+Tide&year=2019&lang=en", { pages: both }), S("another language", "title=Amber+Tide&lang=PT-br", { pages: both }), S("three letters", "title=Amber+Tide&lang=ger", { pages: both }), S("release words in the title", `title=${encodeURIComponent("EN - Amber Tide (2019) [4K] HEVC")}`, { pages: both }), S("signs in the title", `title=${encodeURIComponent("Tom & Pia: 1,000 $ über (x) 'y' ~*! 100% – 映画")}`, { pages: both }),
  S("a viewer's own keys", "title=Own+Keys", { user: 2, pages: both }), S("a key that cannot be opened", "title=Broken+Key", { user: 3, pages: both }), S("no such user in the table", "title=Nobody", { user: 9 }), S("OpenSubtitles only", "title=One+Site", { keys: { openSubtitlesKey: SERVER, subdlKey: "" }, pages: both }), S("SubDL only", "title=One+Site", { keys: { openSubtitlesKey: "", subdlKey: SUB }, pages: both }), S("only Node has the key", "title=Built+In", { inNode: true, left: "server_key" }), S("a version", "title=a&v=1", { left: "shape" }), S("a title given twice", "title=a&title=b", { left: "shape" }), S("a letter that folds oddly", "title=%C5%BFaga+HD", { pages: both }),
  S("OpenSubtitles is ill", "title=Ill+One", { keys: ALL, pages: { [`${OS}/subtitles`]: { status: 503, text: "<html>503</html>" }, [DL]: subs } }), S("SubDL says no", "title=Ill+Two", { pages: { [`${OS}/subtitles`]: found, [DL]: json({ status: false, error: "can't find movie or tv" }) } }), S("SubDL refuses the key", "title=Ill+Three", { pages: { [`${OS}/subtitles`]: found, [DL]: json({ message: "no" }, { status: 403 }) } }), S("pages instead of answers", "title=Ill+Four", { pages: { [`${OS}/subtitles`]: { text: "<html>" }, [DL]: { text: "<html>" } } }), S("both hang up", "title=Ill+Five", { pages: { [`${OS}/subtitles`]: { frame: "none" }, [DL]: { frame: "none" } } }), S("odd answers", "title=Ill+Six", { pages: { [`${OS}/subtitles`]: json({ data: null }), [DL]: json({ status: true, subtitles: null }) } }), S("nothing found is asked again", "title=Ill+Six", { pages: both }), S("packed", "title=Packed", { pages: { [`${OS}/subtitles`]: { ...found, gzip: true }, [DL]: { ...subs, gzip: true } } }), S("OpenSubtitles moved", "title=Moved", { pages: { [`${OS}/subtitles`]: { status: 301, headers: { location: "/api/v1/sorted?x=1" } }, [`${OS}/sorted`]: found } }), S("slow", "title=Slow+Site", { pages: { [`${OS}/subtitles`]: { ...found, wait: 600 }, [DL]: subs } }),
  S("two viewers at once", "title=Together", { together: 2, pages: { [`${OS}/subtitles`]: { ...found, wait: 200 }, [DL]: subs } }),
  S("an episode", "title=Harbour+Lights&season=1&episode=2", { pages: { ...both, ...shows([show(G2, "Harbour Lights (UK)"), show("bad", "Harbour Lights"), show(G1, "Harbour Lights"), show(G3, "Harbour Lights (2021)")]), ...episodes() } }), S("an episode of a year", "title=Harbour+Lights&season=01&episode=0002&year=2021", { pages: { ...both, ...shows([show(G1, "Harbour Lights"), show(G3, "HARBOUR lights (2021)")]), ...episodes("English", `${G3}/1/2`) } }), S("an episode in French", "title=Harbour+Lights&season=1&episode=2&lang=fr", { pages: { ...shows([show(G1, "Harbour-Lights!")]), ...episodes("French") } }), S("an episode in a language without a name", "title=Harbour+Lights&season=1&episode=2&lang=qq", { pages: { ...shows([show(G1, "Harbour Lights")]), ...episodes("qq") } }),
  S("no such show", "title=Harbour+Lights&season=1&episode=3", { keys: NONE, pages: shows([show(G1, "Harbour Nights")]) }), S("no such episode", "title=Harbour+Lights&season=1&episode=4", { pages: shows([show(G1, "Harbour Lights")]) }), S("a season without an episode", "title=Harbour+Lights&season=1", { keys: ALL, pages: both }), S("season 0", "title=Harbour+Lights&season=0&episode=1", { pages: { ...shows([show(G1, "Harbour Lights")]), ...episodes("English", `${G1}/0/1`) } }), S("the show site is ill", "title=Harbour+Lights&season=1&episode=5", { pages: { [`${GD}/shows/search/Harbour%20Lights`]: { status: 500, text: "x" } } }),
  // The file playing.
  S("a film playing", "title=Playing", { play: movie(`${FILM}hash.mkv`), pages: { ...both, "provider.invalid/movie/hash.mkv": { n: 300_000, ranges: true } } }), S("the same film, its hash known", "title=Playing+More", { play: movie(`${FILM}hash.mkv`), pages: both }), S("a film without ranges", "title=Playing", { play: movie(`${FILM}whole.mkv`), pages: { ...both, "provider.invalid/movie/whole.mkv": { n: 5000 } } }), S("a short film", "title=Playing+Short", { play: movie(`${FILM}short.mkv`), pages: { ...both, "provider.invalid/movie/short.mkv": { n: 131_071, ranges: true } } }), S("the shortest film", "title=Playing", { play: movie(`${FILM}enough.mkv`), pages: { ...both, "provider.invalid/movie/enough.mkv": { n: 131_072, ranges: true } } }), S("a film that is gone", "title=Playing+Gone", { play: movie(`${FILM}gone3.mkv`), pages: both }), S("a film that moved", "title=Playing", { play: movie(`${FILM}moved3.mkv`), pages: { ...both, "provider.invalid/movie/moved3.mkv": { status: 302, headers: { location: "/cdn/3.mkv" } }, "provider.invalid/cdn/3.mkv": { n: 200_000, ranges: true } } }), S("a playlist playing", "title=Playing+List", { play: movie(`${FILM}a.M3U8?x=1`), pages: both }), S("a channel playing", "title=Playing+Channel", { play: { resource: "ffrt http://localhost/ch/1_", meta: { itemType: "live", itemId: "7" } }, pages: both }),
  S("a file of the library", "title=Playing", { play: movie("local:8"), pages: both }), S("a short file of the library", "title=Playing", { play: movie("local:1"), pages: both }), S("a file out of the library", "title=Playing", { play: movie("local:5"), pages: both }), S("a foreign token", "title=Playing+Foreign", { play: { ...movie(`${FILM}hash.mkv`), how: "foreign" }, pages: both }), S("an unknown token", "title=a", { play: { ...movie(`${FILM}a.mkv`), how: "unknown" }, left: "token" }), S("a token that is none", "title=Playing+None", { play: { ...movie(`${FILM}hash.mkv`), how: "odd" }, pages: both }),
  S("a file of Jellyfin", "title=Playing+There&lang=en", { play: movie("local:100"), pages: { ...both, [`${JF}/Videos/${jid(100)}/stream?static=true&mediaSourceId=${jid(1100)}`]: { n: 140_000, ranges: true }, [`${JF}/Items/${jid(100)}/RemoteSearch/Subtitles/eng`]: json([{ Id: "srt-eng-1", Name: "There · 1", ProviderName: "Open Subtitles", DownloadCount: 7, IsHashMatch: true }, { Id: "a/b", Name: "no" }, { Id: "srt:2", Comment: "C", DownloadCount: "x" }, { Id: "srt.3" }, { Id: 4 }]) } }), S("a file of Jellyfin, in a language it does not know", "title=Playing+There&lang=qq", { play: movie("local:100"), pages: both }), S("a file of Jellyfin, its search fails", "title=Playing+There&lang=fr", { play: movie("local:100"), pages: { ...both, [`${JF}/Items/${jid(100)}/RemoteSearch/Subtitles/fre`]: { status: 401 } } }),
];

// ---- downloading ------------------------------------------------------------------------------
const SRT = "1\r\n00:00:01,000 --> 00:00:02,500\r\nHello, 1,000 times\r\n\r\n2\r\n00:00:03,000 --> 00:00:04,000\r\n<i>zwölf</i>\r\n";
const latin = Buffer.from(SRT, "latin1"), link = "www.opensubtitles.com/download/abc";
const D = (name: string, id: string | null, more: Partial<Case> = {}): Case => ({ name: `download: ${name}`, path: "/api/v2/subtitles/download", query: id === null ? "" : `id=${encodeURIComponent(id)}`, user: 1, ...more });
const linked = (page: Page, more: Pages = {}): Pages => ({ [`${OS}/download`]: json({ link: `https://${link}`, remaining: 4 }), [link]: page, ...more });
const zip = (files: Record<string, string | Buffer>, level: 0 | 6 = 6) => ({ b64: Buffer.from(zipSync(Object.fromEntries(Object.entries(files).map(([k, v]) => [k, typeof v === "string" ? strToU8(v) : new Uint8Array(v)])), { level, mtime: "2026-01-02" })).toString("base64") });
const Z = (name: string, page: Page, more: Partial<Case> = {}): Case => { const file = `/subtitle/${name.replace(/[^a-z]+/g, "-")}.zip`; return D(`SubDL, ${name}`, `subdl:${file}`, { pages: { [`dl.subdl.com${file}`]: page }, ...more }); };
const whole = Buffer.from(zip({ "a.srt": SRT }).b64, "base64");
const patched = (at: number, bytes: number[]) => { const b = Buffer.from(whole); bytes.forEach((v, i) => { b[at + i] = v; }); return { b64: b.toString("base64") }; };
const listAt = whole.indexOf(Buffer.from([0x50, 0x4b, 1, 2]));
const LOGIN = json({ token: "session word", base_url: "vip-api.opensubtitles.com", user: { allowed_downloads: 20 } }), VIP = "vip-api.opensubtitles.com/api/v1/download";
const downloads: Case[] = [
  D("signed out", "os:1", { user: undefined }), D("no id", null), ...["os:", "os:x", "os:1234567890123", "1", "subdl:/subtitle/../a.zip", "subdl:/subtitle/a.zip?api_key=x", "subdl:http://evil.invalid/a.zip", "gd:short", "gd:a/b", "jfsub:", "jfsub:a/b", "xx:1", ""].map((id) => D(`bad id "${id}"`, id)), D("a range", "os:1", { headers: { range: "bytes=0-9" }, left: "shape" }),
  D("OpenSubtitles", "os:1001", { pages: linked({ text: SRT }) }), D("OpenSubtitles, stored", "os:1001"), D("the older form", null, { query: "fileId=1001" }), D("the older form, not a number", null, { query: "fileId=abc" }), D("both forms", null, { query: "id=os%3A1001&fileId=9" }), D("stored, gzip accepted", "os:1", { headers: { "accept-encoding": "gzip" } }), D("only Node has the key", "os:1002", { inNode: true, left: "server_key" }),
  D("WebVTT", "os:1003", { pages: linked({ text: "﻿WEBVTT\r\n\r\n00:01.000 --> 00:02.000\r\nx\r\n" }) }), D("packed", "os:1004", { pages: linked({ text: SRT, gzip: true }) }), D("in Latin-1", "os:1005", { pages: linked({ b64: latin.toString("base64") }) }), D("ASS", "os:1006", { pages: linked({ text: "[Script Info]\nDialogue: 0,0:00:01.00,0:00:02.00,x\n" }) }), D("a page", "os:1007", { pages: linked({ text: "<html>gone</html>" }) }), D("a script in it", "os:1008", { pages: linked({ text: `${SRT}<script>alert(1)</script>` }) }), D("empty", "os:1009", { pages: linked({ text: " \n" }) }), D("the file is gone", "os:1010", { pages: linked({ status: 410, text: SRT }) }), D("the file hangs up", "os:1011", { pages: linked({ frame: "none" }) }), D("the file is too large", "os:1012", { pages: linked({ n: 5 * 1024 * 1024 + 1 }) }), D("the file moved", "os:1013", { pages: linked({ status: 302, headers: { location: "/files/9.srt" } }, { "www.opensubtitles.com/files/9.srt": { text: SRT } }) }), D("no link", "os:1014", { pages: { [`${OS}/download`]: json({ message: "x" }) } }), D("slow", "os:1015", { pages: linked({ text: SRT, wait: 600 }) }), D("two viewers at once", "os:1016", { together: 2, pages: linked({ text: SRT, wait: 200 }) }), D("two viewers at once, no subtitle", "os:1030", { together: 2, pages: linked({ text: "<html>", wait: 200 }) }), D("no key", "os:1017", { keys: NONE }),
  D("a login of one's own", "os:1018", { user: 2, keys: ALL, pages: { [`${OS}/login`]: LOGIN, [VIP]: json({ link: `https://${link}` }), [link]: { text: SRT } } }), D("a login of one's own, again", "os:1019", { user: 2, pages: { [VIP]: json({ link: `https://${link}` }), [link]: { text: SRT } } }), D("its session ended early", "os:1020", { user: 2, pages: { [VIP]: json({ message: "invalid token" }, { status: 401 }), ...linked({ text: SRT }) } }), D("its daily limit", "os:1021", { user: 2, pages: { [`${OS}/login`]: LOGIN, [VIP]: json({ message: "limit" }, { status: 406 }) } }), D("a login that fails", "os:1022", { user: 4, pages: { [`${OS}/login`]: json({ message: "x" }, { status: 401 }), ...linked({ text: SRT }) } }), D("a password that cannot be opened", "os:1023", { user: 3, pages: linked({ text: SRT }) }),
  S("before the limit", "title=The+Limit", { pages: both }), D("the server's daily limit", "os:1024", { pages: { [`${OS}/download`]: json({ message: "limit" }, { status: 406 }) } }), S("after the limit: its files last", "title=The+Limit"), S("after the limit, asked anew", "title=The+Limit+Again", { pages: both }), D("a stored one all the same", "os:1001"), D("it works again", "os:1025", { pages: linked({ text: SRT }) }), S("its files first again", "title=The+Limit"), D("it is ill", "os:1026", { pages: { [`${OS}/download`]: { status: 503, text: "<html>503</html>" } } }), S("while it is ill", "title=The+Limit"), D("it hangs up", "os:1027", { pages: { [`${OS}/download`]: { frame: "none" } } }),
  Z("one file", zip({ "a.srt": SRT })), Z("not packed", zip({ "a.srt": SRT }, 0)), Z("several files", zip({ "b.srt": SRT.replace("Hello", "B"), "readme.nfo": "x", "A.VTT": VTT })), Z("in a folder", zip({ "sub/é.srt": SRT })), Z("in Latin", zip({ "a.srt": latin })), Z("no subtitle", zip({ "a.txt": SRT, "a.ass": "x" })), Z("nothing in it", zip({})), Z("an empty subtitle", zip({ "a.srt": "" })), Z("a page in it", zip({ "a.srt": "<html>" })), Z("no zip", { text: "<html>limit</html>" }), Z("cut short", { b64: whole.subarray(0, -30).toString("base64") }), Z("broken inside", patched(40, [0xff, 0xff, 0xff, 0xff, 0xff])), Z("another packing", patched(listAt + 10, [12])), Z("a size that is a lie", patched(listAt + 24, [0xff, 0xff, 0xff, 0x7f])), Z("a list out of the file", patched(whole.length - 6, [0xff, 0xff, 0xff])), Z("too large", { n: 5 * 1024 * 1024 + 1 }), Z("refused", { status: 403, text: "x" }), Z("hangs up", { frame: "none" }), Z("no key", zip({ "a.srt": SRT }), { keys: NONE }), Z("a key of ones own", zip({ "a.srt": SRT }), { user: 2, keys: ALL }),
  D("Gestdown", "gd:s1s1s1s1s1", { pages: { [`${GD}/subtitles/download/s1s1s1s1s1`]: { text: SRT } } }), D("Gestdown, gone", "gd:s2s2s2s2s2"), D("Gestdown, hangs up", "gd:s4s4s4s4s4", { pages: { [`${GD}/subtitles/download/s4s4s4s4s4`]: { frame: "none" } } }), D("Gestdown, too large", "gd:s5s5s5s5s5", { pages: { [`${GD}/subtitles/download/s5s5s5s5s5`]: { n: 3 * 1024 * 1024 + 1 } } }),
  D("Jellyfin", "jfsub:srt-eng-1", { jf: "up", pages: { [`${JF}/Providers/Subtitles/Subtitles/srt-eng-1`]: { text: `﻿${SRT}` } } }), D("Jellyfin, an id with signs", "jfsub:srt:2", { pages: { [`${JF}/Providers/Subtitles/Subtitles/srt%3A2`]: { text: SRT } } }), D("Jellyfin, gone", "jfsub:srt.3"), D("Jellyfin, down", "jfsub:srt.4", { jf: "down" }), D("Jellyfin, not set up", "jfsub:srt.5", { jf: "off" }),
];

// ---- kept on ----------------------------------------------------------------------------------
const K = (name: string, body: unknown, more: Partial<Case> = {}): Case => ({ name: `kept: ${name}`, method: "POST", path: "/api/v2/subtitles/kept", user: 1, play: movie(`${FILM}hash.mkv`), body: typeof body === "string" ? body : js(body), ...more });
const good = { id: "os:1001", lang: "en", delayMs: 250, label: "Amber.Tide.1080p" };
const keptOn = { play: movie(`${FILM}hash.mkv`), pages: both };
const kept: Case[] = [
  K("signed out", good, { user: undefined }), K("a disabled account", good, { user: 5 }), K("no id", {}), K("a bad id", { ...good, id: "os:x" }), K("an id that is a number", { ...good, id: 5 }), K("a bad language", { ...good, lang: "english" }), K("a language that is a number", { ...good, lang: 5 }), K("a bad delay", { ...good, delayMs: 60_001 }), K("a delay that is a word", { ...good, delayMs: "x" }, { left: "shape" }), K("a list for a language", { ...good, lang: ["en"] }, { left: "shape" }), K("not JSON", "{", { left: "shape" }), K("a form", "id=os%3A1001", { type: "application/x-www-form-urlencoded", left: "shape" }), K("too long", { ...good, label: "x".repeat(2100) }, { left: "shape" }),
  K("nothing playing", good, { play: undefined }), K("an unknown token", good, { play: { ...movie(`${FILM}a.mkv`), how: "unknown" }, left: "token" }), K("a foreign token", good, { play: { ...movie(`${FILM}hash.mkv`), how: "foreign" } }), K("another viewer's stream", good, { play: { ...movie(`${FILM}hash.mkv`), label: "u2@example.invalid" } }), K("a channel", good, { play: { resource: "ffrt http://localhost/ch/1_", meta: { itemType: "live", itemId: "7" } } }), K("no item", good, { play: movie(`${FILM}hash.mkv`, { itemId: "  " }) }), K("one that was not downloaded", { ...good, id: "os:42" }),
  S("nothing kept yet", "title=Kept+On", keptOn), K("kept", good), K("the same again", good), S("first now", "title=Kept+On", keptOn), K("the timing changes", { ...good, delayMs: -1234.5, label: null }), K("another viewer", { ...good, delayMs: "500", label: " A\u0000 b\n\tc " }, { user: 2, play: { ...movie(`${FILM}hash.mkv`), label: "u2@example.invalid" } }), K("a third, another file", { id: "os:1003", delayMs: null }, { user: 4, play: { ...movie(`${FILM}hash.mkv`), label: "u4@example.invalid" } }), S("two files kept", "title=Kept+On&lang=en", keptOn), S("in another language nothing", "title=Kept+On&lang=fr", keptOn), K("in another language", { id: "gd:s1s1s1s1s1", lang: "FR", label: "" }), S("in that language", "title=Kept+On&lang=FR", keptOn),
  K("another file instead", { id: "subdl:/subtitle/one-file.zip", lang: "en" }), S("one the search does not know", "title=Kept+On", keptOn), K("a file of the library", good, { play: movie("local:8", { itemId: "L1" }) }), S("for that file only", "title=Kept+File", { play: movie("local:8", { itemId: "L1" }), pages: both }), K("an episode of a profile", good, { play: movie(`${FILM}hash.mkv`, { itemType: "episode", profileId: 7 }) }), S("of that profile", "title=Kept+Episode", { play: movie(`${FILM}hash.mkv`, { itemType: "episode", profileId: 7 }), pages: both }), K("half a character", { ...good, label: `x${"\u{1f600}".repeat(120)}` }, { left: "odd_value" }),
];

const NAMED: Record<string, Page> = { found, subs, film: film("x", TRACKS)["provider.invalid/movie/x"] };
const cases = [...infos, ...tracks, ...searches, ...downloads, ...kept];

// ---- the library ------------------------------------------------------------------------------
const files = [{ path: "films/a.mkv", text: `${js(TRACKS)}\n`, pad: 3000 }, { path: "films/b.mkv", text: `${js(TRACKS)}\n`, pad: 3000 }, { path: "films/list.mkv", text: "#EXTM3U\nhttp://127.0.0.1/\n", pad: 100 }, { path: "films/long.mkv", text: `${js(TRACKS)}\n`, pad: 200_001 }, { path: "outside/secret.mkv", text: `${js(TRACKS)}\n`, pad: 3000 }];
type Row = Record<string, unknown>;
const file = (id: number, relPath: string, more: Row = {}): Row => ({ id, itemId: 1, libraryId: 1, root: "$LIB/films", relPath, ...more });
const jf = (id: number, more: Row = {}): Row => ({ id, itemId: 2, libraryId: 2, root: "jellyfin", relPath: `${jid(id)}/${jid(id + 1000)}`, ...more });
const media: Row[] = [
  file(1, "a.mkv", { sidecars: js([{ relPath: "a.en.srt", language: "en", forced: false, format: "srt" }, { relPath: "a.srt", language: null, forced: false, format: "srt" }]) }), file(2, "b.mkv", { sidecars: js([{ relPath: "b.srt", language: "ger", forced: true }, { relPath: "c.srt", language: "lao" }, { relPath: "d.srt", language: "", forced: null }, { relPath: "e.srt", language: "ZZZ", forced: 1 }]) }), file(3, "gone.mkv"), file(4, "a.mkv", { missingSince: "2026-01-02 10:00:00.000 +00:00" }), file(5, "../outside/secret.mkv"), file(6, "list.mkv"), file(7, "a.mkv", { sidecars: js([{ relPath: "x.srt", language: "pt-BR" }]) }), file(8, "long.mkv"),
  jf(100, { duration: 5400.5, videoCodec: "h264", audioTracks: js([{ index: 1, codec: "aac", language: "eng", title: null, channels: 2, default: true }]), subtitleTracks: js([{ index: 3, codec: "subrip", language: null, title: "Signs" }]), sidecars: js([{ relPath: "jf:4", language: "eng", forced: true, format: "srt" }]) }), jf(101), jf(102, { audioTracks: js({ a: 1 }) }), jf(103, { relPath: "not/ids" }),
];
const open = (text: string) => `open:${text}`;
const tables: Record<string, Row[]> = {
  config_profiles: [{ id: 3, name: "one", config: "{}", isActive: 1, isEnabled: 1 }],
  libraries: [{ id: 1, name: "Films", kind: "movies", source: "folders", folders: js(["$LIB/films"]) }, { id: 2, name: "There", kind: "movies", source: "jellyfin", folders: js([jid(1)]) }],
  media_files: media,
  users: [{ id: 1 }, { id: 2, openSubtitlesUsername: "mara", openSubtitlesPasswordEnc: open(PASS), openSubtitlesApiKeyEnc: open(OWN), subdlApiKeyEnc: open(OWNSUB) }, { id: 3, openSubtitlesUsername: "ida", openSubtitlesPasswordEnc: "broken", openSubtitlesApiKeyEnc: "broken", subdlApiKeyEnc: "broken" }, { id: 4, openSubtitlesUsername: "nils", openSubtitlesPasswordEnc: open("no") }, { id: 5, isActive: 0 }].map((u) => ({ email: `u${u.id}@example.invalid`, role: "user", isActive: 1, ...u })),
  subtitle_files: [{ key: "os:1", vtt: `WEBVTT\n\n${"00:01.000 --> 00:02.000\nstored\n\n".repeat(60)}` }],
};

async function main() {
  for (const f of files) {
    fs.mkdirSync(path.dirname(path.join(LIB, f.path)), { recursive: true });
    fs.writeFileSync(path.join(LIB, f.path), bodyOf(f));
  }
  let pages: Pages = {}, token = "none", films = 0, holding = 0, held = 0;
  let asked: { asked: string; headers: Record<string, string>; body?: string }[] = [];
  const later = (ms: number) => new Promise((r) => setTimeout(r, ms));
  const stub = http.createServer(async (req, res) => {
    const site = req.headers["x-site"] ? String(req.headers["x-site"]) : req.headers.host === `127.0.0.1:${port}` ? JF : String(req.headers.host).split(":")[0];
    let body = "";
    for await (const chunk of req) body += chunk;
    const target = site + req.url;
    const page = pages[target] ?? pages[target.split("?")[0]] ?? { status: 404, text: "no such page" };
    if (site.endsWith(".invalid")) {
      films++;
      held = Math.max(held, ++holding);
      res.on("close", () => { holding--; });
    } else {
      const headers: Record<string, string> = {};
      for (const k of ["api-key", "authorization", "accept", "user-agent", "content-type", "x-emby-token", "range"]) if (req.headers[k] && !(site === JF && k === "user-agent")) headers[k] = String(req.headers[k]);
      asked.push({ asked: `${req.method} ${target}`, headers, ...(body ? { body } : {}) });
    }
    if (page.wait) await later(page.wait);
    if (page.frame === "none") return void req.socket.destroy();
    let sent = bodyOf(page), status = page.status ?? 200;
    const headers: Record<string, string> = { ...page.headers };
    if (headers.location) headers.location = headers.location.replace(".invalid", `.invalid:${port}`);
    if (page.gzip) { sent = zlib.gzipSync(sent); headers["content-encoding"] = "gzip"; }
    const range = /^bytes=(\d+)-(\d*)$/.exec(String(req.headers.range ?? ""));
    if (range && page.ranges && status === 200) {
      const all = sent.length, from = Number(range[1]), to = Math.min(range[2] ? Number(range[2]) : all - 1, all - 1);
      status = 206;
      headers["content-range"] = `bytes ${from}-${to}/${all}`;
      sent = sent.subarray(from, to + 1);
    }
    res.writeHead(status, { ...headers, "content-length": String(sent.length + (page.frame === "open" ? 1000 : 0)) });
    if (page.frame === "open") res.write(sent); else res.end(sent);
  });
  await new Promise<void>((done) => stub.listen(0, "127.0.0.1", done));
  const port = (stub.address() as AddressInfo).port;
  const named = (text: string) => text.replaceAll(token, "TOKEN").replaceAll(`127.0.0.1:${port}`, JF).replaceAll(`:${port}`, "");

  // Every site is the stand-in; its name goes along. The rest of axios is as it is.
  const { default: axios } = await import("axios");
  const SITES = ["api.opensubtitles.com", "vip-api.opensubtitles.com", "www.opensubtitles.com", "api.subdl.com", "dl.subdl.com", "api.gestdown.info"];
  const required = createRequire(import.meta.url)("axios");
  for (const client of new Set([axios, required.default ?? required])) {
    const send = (client as any).getAdapter("http");
    (client as any).defaults.adapter = (config: any) => {
      const url = /^https:\/\/([^/]+)(.*)$/s.exec(config.url);
      if (!url) return send(config);
      assert.ok(SITES.includes(url[1]), `nobody answers for ${url[1]}`);
      config.headers.set("x-site", url[1]);
      return send({ ...config, url: `http://127.0.0.1:${port}${url[2]}` });
    };
  }

  const { initDB, sequelize } = await import("../../../src/db");
  await initDB();
  const { loadSettings, saveSetting } = await import("../../../src/config/settings");
  await loadSettings();
  const { encryptSecret } = await import("../../../src/auth/crypto");
  const real = (v: unknown) => typeof v !== "string" ? v : v.startsWith("open:") ? encryptSecret(v.slice(5)) : v.replaceAll("$LIB", v.startsWith("[") ? js(LIB).slice(1, -1) : LIB);
  for (const [table, rows] of Object.entries(tables)) for (const r of rows) {
    const full = { createdAt: "2026-01-01 10:00:00.000 +00:00", updatedAt: "2026-01-01 10:00:00.000 +00:00", ...r };
    await sequelize.query(`INSERT INTO \`${table}\` (${Object.keys(full).map((k) => `\`${k}\``).join(",")}) VALUES (${Object.keys(full).map(() => "?").join(",")})`, { replacements: Object.values(full).map(real) });
  }
  const Hapi = await import("@hapi/hapi");
  const { serverConfig, initialConfig } = await import("../../../src/config/server");
  const { registerRouteGate } = await import("../../../src/auth/routeGate");
  const { registerSecurityHeaders } = await import("../../../src/infra/webApp");
  const { registerHttpCaching } = await import("../../../src/infra/httpCaching");
  const { createJWT } = await import("../../../src/auth/jwt");
  const media = await import("../../../src/routes/streaming/subtitles");
  const online = await import("../../../src/routes/stalkerV2/subtitles");
  const tokens = await import("../../../src/services/StreamTokens");
  // Security events are written together, some time later: at once here.
  const wait = globalThis.setTimeout;
  (globalThis as any).setTimeout = (fn: any, ms?: number, ...more: any[]) => wait(fn, ms === 2000 ? 1 : ms, ...more);
  const { SecurityEvent } = await import("../../../src/models/SecurityEvent");
  Object.assign(initialConfig, { providerType: "xtream", hostname: "provider.invalid", port, https: false });
  await saveSetting("jellyfinApiKey", "jellyfin-word");
  await saveSetting("jellyfinUrl", `http://127.0.0.1:${port}`);

  const server = Hapi.server({ routes: serverConfig.routes, host: "127.0.0.1", port: 0 });
  registerRouteGate(server);
  server.route([...media.subtitleRoutes, ...online.subtitleRoutes]);
  registerHttpCaching(server);
  registerSecurityHeaders(server);
  await server.start();

  interface Answer { status: number; headers: Record<string, string>; body: Buffer }
  const ask = (c: Case, url: string, leaves = false) => new Promise<Answer>((resolve, reject) => {
    const headers: Record<string, string> = { ...c.headers };
    if (c.user !== undefined) headers.authorization = `Bearer ${createJWT({ userId: c.user, email: `u${c.user}@example.invalid`, role: "user" })}`;
    if (c.body !== undefined) { headers["content-type"] = c.type ?? "application/json"; headers["content-length"] = String(Buffer.byteLength(c.body)); }
    const req = http.request({ host: "127.0.0.1", port: server.info.port as number, method: c.method ?? "GET", path: url, headers, agent: false }, (res) => {
      const chunks: Buffer[] = [];
      const done = () => {
        const out: Record<string, string> = {};
        for (const [k, v] of Object.entries(res.headers)) if (!["connection", "keep-alive", "transfer-encoding", "date", "x-iptv", "x-catalog-version", "x-home-version"].includes(k)) out[k] = String(v);
        resolve({ status: res.statusCode!, headers: out, body: Buffer.concat(chunks) });
      };
      res.on("data", (d) => { chunks.push(d); if (leaves) { done(); req.destroy(); } });
      res.on("end", done);
      res.on("error", () => undefined);
    });
    req.on("error", (e) => (leaves ? undefined : reject(e)));
    req.end(c.body);
  });
  const rows = async (sql: string) => js((await sequelize.query(sql))[0]);
  const FILES = "SELECT key, vtt FROM subtitle_files ORDER BY key", CHOICES = "SELECT profileId, itemType, itemId, lang, userId, subtitleKey, label, delayMs FROM subtitle_choices ORDER BY id";
  const moved = async () => js((await sequelize.query("SELECT id, updatedAt FROM subtitle_choices ORDER BY id"))[0]);

  const out: string[] = [], seen = new Set<string>(), texts: string[] = [];
  const short = (text: string) => {
    if (text.length < 200) return text;
    if (!texts.includes(text)) texts.push(text);
    return texts.indexOf(text);
  };
  const byName = new Map(Object.entries(NAMED).map(([name, page]) => [js(page), name]));
  const written = (c: Case) => ({ ...c, ...(c.pages ? { pages: Object.fromEntries(Object.entries(c.pages).map(([k, page]) => [k, byName.get(js(page)) ?? page])) } : {}) });
  let left = 0;
  let keptFiles = await rows(FILES), keptChoices = await rows(CHOICES);
  for (const c of cases) {
    assert.ok(!seen.has(c.name), `twice: ${c.name}`);
    seen.add(c.name);
    if (c.left) { left++; out.push(js(written(c))); continue; }
    pages = c.pages ?? {};
    for (const [k, v] of Object.entries(c.keys ?? {})) await saveSetting(k, v);
    if (c.jf) await saveSetting("jellyfinUrl", c.jf === "off" ? "" : c.jf === "down" ? "http://127.0.0.1:1" : `http://127.0.0.1:${port}`);
    token = "none";
    const events = Number(await SecurityEvent.count());
    let query = c.query ?? "";
    if (c.play) {
      const { resource, meta, how, label } = c.play;
      token = tokens.mintStreamToken(resource.replace(".invalid/", `.invalid:${port}/`), label ?? `u${c.user ?? 1}@example.invalid`, undefined, (meta ?? {}) as any);
      const entry = tokens.heldToken(token)!;
      if (how === "foreign") entry.firstIp = "203.0.113.77";
      if (how === "ended") entry.lastSeen = 0;
      if (how === "odd") token += "x";
      query = [query, `t=${token}`].filter(Boolean).join("&");
    }
    asked = []; films = held = 0;
    missing = c.missing ?? false;
    const url = `${c.path}${query ? `?${query}` : ""}`;
    const stamps = await moved();
    // Not recorded without ffmpeg where Rust hands it to Node; a second moves the clock on for `updatedAt`.
    await later(3);
    const isBroken = c.rust && c.missing;
    const answers = isBroken ? [] : await Promise.all(Array.from({ length: c.together ?? 1 }, () => ask(c, url, c.leaves)));
    if (c.leaves) {
      for (let i = 0; i < 100 && (children.size || holding); i++) await later(20);
      assert.equal(children.size + holding, 0, "ffmpeg ends when the viewer leaves");
    }
    if (c.play?.how === "foreign" || c.play?.label) for (let i = 0; i < 40 && Number(await SecurityEvent.count()) === events; i++) await later(20);
    const fresh = (await SecurityEvent.findAll({ offset: events, limit: 10, order: [["id", "ASC"]], raw: true })) as any[];
    const answer = answers[0];
    for (const other of answers.slice(1)) assert.ok(other.body.equals(answer.body), c.name);
    const text = answer && (answer.headers["content-encoding"] === "gzip" ? zlib.gunzipSync(answer.body) : answer.body).toString("utf8");
    const nowFiles = await rows(FILES), nowChoices = await rows(CHOICES), nowStamps = await moved();
    asked.sort((a, b) => (a.asked < b.asked ? -1 : a.asked > b.asked ? 1 : 0));
    // Only once: what the second viewer asked again is not a question of the first.
    const sites = c.together ? asked.filter((a, i) => i === 0 || js(a) !== js(asked[i - 1])) : asked;
    const headers = answer && Object.fromEntries(Object.entries(answer.headers).filter(([k]) => k !== "content-length" || answer.headers["content-encoding"] !== "gzip"));
    // The stored text is long and the same for many: once is enough.
    const isStored = keptFiles !== nowFiles;
    out.push(js({
      ...written(c), ...(answer ? { answer: { status: answer.status, headers, text: short(named(text!)) } } : {}),
      ...(sites.length ? { asked: sites.map((a) => ({ ...a, asked: named(a.asked) })) } : {}), ...(films ? { films, held } : {}),
      ...(isStored ? { files: JSON.parse(nowFiles).map((r: any) => r.key) } : {}), ...(nowChoices !== keptChoices || nowStamps !== stamps ? { choices: JSON.parse(nowChoices) } : {}),
      ...(fresh.length ? { events: fresh.map((e) => ({ kind: e.kind, path: e.path, detail: e.detail, user: e.userId })) } : {}),
    }));
    keptFiles = nowFiles; keptChoices = nowChoices;
  }

  const text = `{"sealedWith":${js(SECRET)},\n"library":${js(files)},\n"tables":${js(tables)},\n"pages":${js(NAMED)},\n"texts":[\n${texts.map((t) => js(t)).join(",\n")}\n],\n"cases":[\n${out.join(",\n")}\n]}\n`;
  assert.ok(!text.includes(js(TMP).slice(1, -1)) && !text.includes(`:${port}`), "a place of this machine is in the recording");
  fs.writeFileSync(path.join(here, "subtitles.json"), text);
  await sequelize.close();
  console.log(`subtitles.json: ${cases.length} requests, ${left} left to Node, ${text.length} bytes`);
}

main().then(() => 0, (e) => { console.error(e); return 1; }).then((code) => {
  try { fs.rmSync(TMP, { recursive: true, force: true }); } catch { /* something is still open */ }
  process.exit(code);
});
