// Writes rust/tests/cases/local-files.json: My Library's files and pictures as Node's own routes
// answer them through hapi (GET and HEAD /api/local/*, /api/images/local, and /api/v2/movie-link for a
// file of the library), for rust/crates/media/src/local_files.rs, local_images.rs and jellyfin_relay.rs.
//
// The library is made in a temporary folder: `files` and `links` say of what, so that the replay makes
// the same one ($LIB in the tables is its place). File bytes are a pattern (byte i is i % 251);
// `sparse` files hold it only from `mark` on. Jellyfin is a stand-in on this machine, which answers
// from the case's `pages` by path; it is written as jellyfin.invalid, the API key as APIWORD, a part's signature as SIGN, and a
// viewer's own Jellyfin login as LOGIN. The app is a plain HTTP client on a real connection.
//
// `left`: Rust leaves the request to Node, for this reason (Node may need ffmpeg: not asked here).
// `rust`: where Rust answers differently on purpose, and why; `like` names the case whose answer it
// gives, `n` the length of its picture. `posix`: the same for a path only Windows understands, on any other system.
// `changes`: a file that changes while it is sent. All secrets are made anew by each run.
// Run: node scripts/in-temp.mjs rust/tests/cases/gen-local-files.ts
import crypto from "crypto";
import { execFileSync } from "child_process";
import fs from "fs";
import http from "http";
import os from "os";
import path from "path";
import zlib from "zlib";
import type { AddressInfo } from "net";

const words = (n: number) => Array.from({ length: n }, () => ["amber", "birch", "cedar", "delta", "ember", "fjord", "grove", "heron"][crypto.randomInt(8)]).join(" ");
const random = (bytes = 16) => crypto.randomBytes(bytes).toString("hex");
const SECRET = words(16), KEY = random(), LOGIN = random();
const TMP = fs.mkdtempSync(path.join(os.tmpdir(), "pc-gen-local-files-"));
const LIB = path.join(TMP, "tree");
process.env.SQLITE_DB_PATH = TMP;
process.env.JWT_SECRET = SECRET;
process.env.LOG_LEVEL = "fatal";
for (const name of ["TRUSTED_PROXIES", "JELLYFIN_URL", "JELLYFIN_API_KEY", "PUBLIC_BASE_URL", "PORTALCAST_FRONT_TOKEN", "PORTALCAST_CONTROL_SOCKET", "PORTALCAST_CONTROL_PORT"]) delete process.env[name];
const here = path.dirname(new URL(import.meta.url).pathname.replace(/^\/([A-Za-z]:)/, "$1"));

const pattern = (n: number, from = 0) => Buffer.from(Array.from({ length: n }, (_, i) => (from + i) % 251));
const sha1 = (b: Buffer | string) => crypto.createHash("sha1").update(b).digest("hex");

// ---- the library ------------------------------------------------------------------------------
interface Made { path: string; n?: number; text?: string; b64?: string; sparse?: number; mark?: number }
const files: Made[] = [];
const make = (p: string, more: Omit<Made, "path"> = {}) => { files.push({ path: p, ...(Object.keys(more).length ? more : { n: 5000 }) }); };
type Row = Record<string, unknown>;
const media: Row[] = [], items: Row[] = [];
const FILMS = "$LIB/films", SHOWS = "$LIB/shows";
const file = (id: number, relPath: string, more: Row = {}) => { media.push({ id, itemId: 1, libraryId: 1, root: FILMS, relPath, size: 5000, mtimeMs: 1767261600000, container: path.extname(relPath).slice(1), ...more }); return id; };
const item = (id: number, relPath: string, art: unknown, more: Row = {}) => { items.push({ id, libraryId: 1, kind: "movie", root: FILMS, relPath, name: `Title ${id}`, art: art === null ? null : JSON.stringify(art), ...more }); return id; };

const AMBER = "Amber Tide (2019)";
make(`films/${AMBER}/${AMBER}.mkv`);
make(`films/${AMBER}/poster.jpg`, { n: 3000 }); make(`films/${AMBER}/backdrop.png`, { n: 300_000 }); make(`films/${AMBER}/logo.webp`, { n: 900 });
make(`films/${AMBER}/folder.gif`, { n: 100 }); make(`films/${AMBER}/notes.txt`, { text: "not for anybody" });
const SRT = "1\r\n00:00:01,000 --> 00:00:02,500\r\nHello, 1,000 times\r\n\r\n2\r\n00:00:03,000 --> 00:00:04,000\r\n<i>Two</i>\r\n";
make(`films/${AMBER}/a.en.srt`, { text: SRT }); make(`films/${AMBER}/a.de.vtt`, { text: "WEBVTT\n\n00:01.000 --> 00:02.000\nHallo\n" });
make(`films/${AMBER}/a.fr.ass`, { text: "[Script Info]\n" }); make(`films/${AMBER}/page.srt`, { text: "<html>gone</html>" });
make(`films/${AMBER}/script.srt`, { text: `${SRT}\n< script>alert(1)</script>` }); make(`films/${AMBER}/long.srt`, { text: SRT.repeat(60) });
make(`films/${AMBER}/old.srt`, { b64: Buffer.concat([Buffer.from([0xef, 0xbb, 0xbf]), Buffer.from("1\r00:00:01,000 --> 00:00:02,500\rCaf"), Buffer.from([0xe9, 0x20, 0xff]), Buffer.from("\r")]).toString("base64") });
make(`films/${AMBER}/odd.srt`, { text: "\u2028 1:02:03.4\u00a0-->\u30001:02:04.5\nx\n<\u00a0IFRAMEs>" });
make("films/Big One.mkv", { sparse: 5 * 1024 ** 3 + 7, mark: 5 * 1024 ** 3 - 4096 });
make("films/Tiny.mp4", { n: 1 }); make("films/Empty.mp4", { n: 0 }); make("films/Zwölf – 映画 #1 %20 'x'.mkv", { n: 800 }); make("films/No Name", { n: 700 });
const KINDS = ["m4v", "webm", "mov", "avi", "ts", "m2ts", "mpg", "mpeg", "wmv", "flv", "3gp", "MKV", "xyz"];
for (const k of KINDS) make(`films/kinds/v.${k}`, { n: 1500 });
make("shows/Harbour/Season 01/e1.mkv"); make("shows/Harbour/Season 01/metadata/e1.jpg", { n: 1200 }); make("shows/Harbour/Season 01/e2-thumb.png", { n: 1300 });
make("moved/kept.mkv", { n: 640 });
// Beside the library, not in it.
make("outside/secret.mkv", { n: 60 }); make("outside/secret.jpg", { n: 60 }); make("outside/secret.srt", { text: SRT }); make("films2/other.mkv", { n: 61 });
make("custom/movie_77/poster.jpg", { n: 2000 }); make("custom/movie_77/logo.png", { n: 500 }); make("custom/movie_77/backdrop.gif", { n: 500 }); make("custom/series_5-a/poster.webp", { n: 400 });
/** Folders reached by another name: the first leads out of the library, the second stays in it. */
const links = [{ path: "films/Elsewhere", to: "outside" }, { path: "films/Again", to: `films/${AMBER}` }];

const side = (relPath: string, format: string) => ({ relPath: `${AMBER}/${relPath}`, language: null, forced: false, format });
file(1, `${AMBER}/${AMBER}.mkv`, { sidecars: JSON.stringify([side("a.en.srt", "srt"), side("a.de.vtt", "vtt"), side("a.fr.ass", "ass"), side("page.srt", "srt"), side("script.srt", "srt"), side("long.srt", "srt"), side("old.srt", "srt"), side("gone.srt", "srt"), { relPath: "../outside/secret.srt", format: "srt" }, { relPath: "../outside/secret.ass", format: "ass" }, null, side("odd.srt", "srt")]) });
file(2, "Big One.mkv"); file(3, "Tiny.mp4"); file(4, "Empty.mp4"); file(5, "Zwölf – 映画 #1 %20 'x'.mkv"); file(6, "No Name");
file(7, `${AMBER}/gone.mkv`); file(8, `${AMBER}/${AMBER}.mkv`, { missingSince: "2026-01-02 10:00:00.000 +00:00" });
file(9, "../outside/secret.mkv"); file(10, "Elsewhere/secret.mkv"); file(11, `Again/${AMBER}.mkv`);
file(12, "kept.mkv", { root: "$LIB/moved" }); file(13, "e", { root: `$LIB/films/${AMBER}/../../outside`, relPath: "secret.mkv" });
file(14, `${AMBER}\\${AMBER}.mkv`); file(15, `${AMBER}/./${AMBER}.mkv`); file(16, "other.mkv", { root: "$LIB/films2" }); file(17, AMBER);
file(18, `${AMBER}.mkv`, { root: `${FILMS}/${AMBER}` }); file(19, "kept.mkv", { libraryId: 99 }); file(20, "/etc/hostname"); file(21, "nowhere.mkv", { root: "D:\\films" });
file(22, `Harbour/Season 01/e1.mkv`, { root: SHOWS, libraryId: 2, itemId: 3, season: 1, episode: 1, thumb: "Harbour/Season 01/metadata/e1.jpg" });
file(23, "Harbour/Season 01/e2.mkv", { root: SHOWS, libraryId: 2, itemId: 3, season: 1, episode: 2, thumb: "Harbour\\Season 01\\e2-thumb.png" });
file(24, "Harbour/Season 01/e3.mkv", { root: SHOWS, libraryId: 2, itemId: 3, season: 1, episode: 3, thumb: "../outside/secret.jpg" });
file(25, "Harbour/Season 01/e4.mkv", { root: SHOWS, libraryId: 2, itemId: 3, season: 1, episode: 4, thumb: null });
file(26, `${AMBER}/${AMBER}.mkv`, { sidecars: "[" });
KINDS.forEach((k, i) => file(30 + i, `kinds/v.${k}`));

const jid = (n: number) => n.toString(16).padStart(32, "0");
const DASHED = "00000000-0000-0000-0000-0000000000B7";
const jf = (id: number, more: Row = {}) => { media.push({ id, itemId: 10, libraryId: 3, root: "jellyfin", relPath: `${jid(id)}/${jid(id + 1000)}`, size: 5000, container: "mkv", remotePath: "/data/x.mkv", ...more }); return id; };
jf(100, { sidecars: JSON.stringify([{ relPath: "jf:3", format: "subrip" }, { relPath: "jf:4", format: "ass" }, { relPath: "jf:1000", format: "srt" }, { relPath: "jf:x", format: "srt" }]) });
jf(101, { container: "mp4" }); jf(102, { container: null }); jf(103, { relPath: "not/ids" }); jf(104, { relPath: `${DASHED}/${jid(5)}/more` }); jf(105, { thumb: "jellyfin", episode: 1, season: 1 }); jf(106, { episode: 2 });

item(1, AMBER, { poster: "poster.jpg", backdrop: "backdrop.png", logo: "logo.webp", v: 5 });
item(2, AMBER, { poster: "gone.jpg", backdrop: "folder.gif", logo: "../../outside/secret.jpg", v: 5 });
item(3, "Harbour", null, { kind: "series", root: SHOWS, libraryId: 2 });
item(4, "Elsewhere", { poster: "secret.jpg" }); item(5, `films/${AMBER}`, { poster: "poster.jpg" }, { root: "$LIB" }); item(6, AMBER, { poster: 7 }); item(7, "Again", { poster: "poster.jpg" });
item(10, jid(0xb0), { poster: "Primary", backdrop: "Backdrop", logo: "Logo", v: 9 }, { root: "jellyfin", libraryId: 3 });
item(11, jid(0xb1), { poster: "Primary" }, { root: "jellyfin", libraryId: 3 }); item(12, "no id", { poster: "Primary" }, { root: "jellyfin", libraryId: 3 });

const content = [
  { id: "movie_77", artLocked: { poster: "poster.jpg", logo: "logo.png", backdrop: "backdrop.gif", v: 1 } }, { id: "movie_78", artLocked: { poster: "@movie_77", v: 1 } }, { id: "movie_79", artLocked: null },
  { id: "series_5-a", artLocked: JSON.stringify({ poster: "poster.webp" }) }, { id: "movie_80", artLocked: { poster: "../../outside/secret.jpg" } }, { id: "movie_81", artLocked: { poster: "@movie_82" } }, { id: "movie_82", artLocked: { poster: "@movie_404" } },
  { id: "movie_83", artLocked: { poster: "@movie_84" } }, { id: "movie_84", artLocked: { poster: "@movie_83" } },
].map((r) => ({ ...r, artLocked: r.artLocked === null ? null : JSON.stringify(r.artLocked) }));

// ---- what is asked ----------------------------------------------------------------------------
interface Page { status?: number; headers?: [string, string][]; n?: number; text?: string; b64?: string; frame?: "length" | "chunked" | "cut" | "none"; wait?: number; when?: Record<string, Page> }
type Jf = "up" | "down" | "off";
type Rust = { why: string; like: string; n?: number };
interface Case {
  name: string; method?: string; headers?: Record<string, string>; jf?: Jf; pages?: Record<string, Page>; left?: string; rust?: Rust; posix?: string;
  /** A file by its token (`path`, `resource`), or a picture by its address (`a`, `s`, `w`), or a link (`link`). */
  path?: string; resource?: string; p?: string; sign?: string; how?: "foreign" | "ended" | "unknown" | "none" | "twice"; more?: string; meta?: object;
  a?: string; s?: string; query?: string;
  link?: string; viewer?: { userId: number; email?: string }; set?: Record<string, unknown>;
}
const GONE = "a file that is gone", NO_PICTURE = "a picture that is gone";
const S = (name: string, id: number, more: Partial<Case> = {}): Case => ({ name, path: "/api/local/stream", resource: `local:${id}`, ...more });
const R = (range: string, more: Record<string, string> = {}) => ({ headers: { range, ...more } });
const GZ = { "accept-encoding": "gzip, deflate" }, ORIGIN = { origin: "https://app.example.org" };
const big = 5 * 1024 ** 3;

const streams: Case[] = [
  S("a file whole", 1), S("a file, HEAD", 1, { method: "HEAD" }), S("a file, with an origin", 1, { headers: ORIGIN }), S("a file, gzip accepted", 1, { headers: GZ }), S("a file, more in the query", 1, { more: "&m3u8=1&x=a+b" }),
  ...["bytes=0-", "bytes=0-0", "bytes=0-1", "bytes=1000-1999", "bytes=4999-", "bytes=4999-9999", "bytes=-1", "bytes=-100", "bytes=-5000", "bytes=-9000", "bytes=0-99999", "bytes=0-99999999999999999999999"].map((r) => S(`range ${r}`, 1, R(r))),
  ...["bytes=5000-", "bytes=5000-5001", "bytes=9-3", "bytes=-0", "bytes=-", "bytes=abc", "bytes=0-1,5-6", "bytes= 0-1", "BYTES=0-1", "items=0-1", "bytes=99999999999999999999999-", "0-1"].map((r) => S(`no range ${r}`, 1, R(r))),
  S("no range, with an origin", 1, R("bytes=5000-", ORIGIN)), S("no range, HEAD", 1, { method: "HEAD", ...R("bytes=5000-") }), S("range, HEAD", 1, { method: "HEAD", ...R("bytes=10-19") }),
  S("range with If-Range", 1, R("bytes=0-9", { "if-range": '"abc"' })), S("range, gzip accepted", 1, R("bytes=0-1999", GZ)), S("If-None-Match and If-Modified-Since", 1, { headers: { "if-none-match": "*", "if-modified-since": "Tue, 22 Dec 2026 10:00:00 GMT" } }),
  S("beyond 4 GB: the last bytes", 2, R("bytes=-20")), S("beyond 4 GB: the middle", 2, R(`bytes=${big - 4000}-${big - 3001}`)), S("beyond 4 GB: to the end", 2, R(`bytes=${big - 100}-`)), S("beyond 4 GB: across it", 2, R(`bytes=${4 * 1024 ** 3 - 10}-${4 * 1024 ** 3 + 9}`)), S("beyond 4 GB: HEAD", 2, { method: "HEAD" }), S("beyond 4 GB: past the end", 2, R(`bytes=${big + 7}-`)),
  S("one byte", 3), S("one byte, its range", 3, R("bytes=0-0")), S("one byte, past it", 3, R("bytes=1-")), S("an empty file", 4, { left: "empty_file" }), S("an empty file, a range", 4, R("bytes=0-")), S("an empty file, HEAD", 4, { method: "HEAD", left: "empty_file" }),
  S("a name in all scripts", 5), S("no extension", 6), S("no extension, gzip accepted, a range", 6, R("bytes=0-99", GZ)), ...KINDS.map((k, i) => S(`a .${k}`, 30 + i)),
  S("an episode", 22, { meta: { kind: "series" } }),
  S(GONE, 7), S("a file that is gone, HEAD", 7, { method: "HEAD" }), S("a file marked missing", 8), S("a row that is gone", 999), S("a folder", 17),
  S("a file moved to another folder of the library", 12), S("a file below one of the library's folders", 18), S("dots in the path", 15), S("a link inside the library", 11), S("a path of Windows", 14, { posix: GONE }),
  S("a path out of the library", 9), S("a link out of the library", 10), S("a folder out of the library", 13), S("a folder that only starts like the library's", 16),
  S("a library that is gone", 19), S("a path from the root", 20), S("a drive that is not here", 21),
  S("a foreign token", 1, { how: "foreign" }), S("an ended token", 1, { how: "ended" }), S("an unknown token", 1, { how: "unknown", left: "token" }), S("no token", 1, { how: "none", left: "token" }), S("two tokens", 1, { how: "twice", left: "token" }), S("a foreign token, HEAD", 1, { how: "foreign", method: "HEAD" }),
  S("a token for a provider's file", 1, { resource: "http://cdn.invalid/7.mp4" }), S("a token for another kind of thing", 1, { resource: "local:1x" }), S("two ranges sent apart", 1, { headers: { range: "bytes=0-1", "content-length": "5" }, left: "shape" }),
];

const sub = (name: string, id: number, s: string | null, more: Partial<Case> = {}): Case => ({ name: `subtitle: ${name}`, path: "/api/local/subtitle", resource: `local:${id}`, more: s === null ? "" : `&s=${s}`, ...more });
const VTT: [string, string] = ["Content-Type", "text/vtt; charset=utf-8"];
const sidecarUrl = (id: number, n: number) => `/Videos/${jid(id)}/${jid(id + 1000)}/Subtitles/${n}/0/Stream.vtt`;
const subtitles: Case[] = [
  sub("srt", 1, "0"), sub("vtt", 1, "1"), sub("ass", 1, "2", { left: "ffmpeg" }), sub("a page", 1, "3"), sub("a script in it", 1, "4"), sub("long", 1, "5"), sub("long, gzip accepted", 1, "5", { headers: { ...GZ, ...ORIGIN } }), sub("long, a range", 1, "5", R("bytes=0-99")), sub("not UTF-8, old line ends", 1, "6"), sub("gone", 1, "7"),
  sub("HEAD", 1, "0", { method: "HEAD" }), sub("a range", 1, "0", R("bytes=0-5")), sub("a range past it", 1, "0", R("bytes=9999-")), sub("odd white space", 1, "11"),
  sub("out of the library", 1, "8"), sub("ass, out of the library", 1, "9"), sub("null in the list", 1, "10"), sub("no such number", 1, "99"), sub("below zero", 1, "-1"), sub("half", 1, "0.5"), sub("a word", 1, "x"), sub("no number", 1, null), sub("an empty number", 1, ""), sub("1.0", 1, "1.0"), sub("1e0", 1, "%201e0"), sub("0x1", 1, "0x1", { left: "shape" }), sub("two numbers", 1, "0&s=1", { left: "shape" }),
  sub("a file without any", 3, "0"), sub("a list that is broken", 26, "0", { left: "odd_value" }), sub("a foreign token", 1, "0", { how: "foreign" }), sub("a file marked missing", 8, "0"),
  sub("Jellyfin's", 100, "0", { pages: { [sidecarUrl(100, 3)]: { headers: [VTT], text: "WEBVTT\n\n00:01.000 --> 00:02.000\nHi\n" } } }), sub("Jellyfin's ass", 100, "1", { pages: { [sidecarUrl(100, 4)]: { headers: [VTT], text: "WEBVTT\n", frame: "chunked" } } }), sub("Jellyfin's, a number too high", 100, "2"), sub("Jellyfin's, no number", 100, "3"), sub("Jellyfin's, gone there", 100, "0", { pages: {} }), sub("Jellyfin's, down", 100, "0", { jf: "down" }),
];

const video = (id: number) => `/Videos/${jid(id)}/stream?static=true&mediaSourceId=${jid(id + 1000)}`;
const MKV: [string, string] = ["Content-Type", "video/x-matroska"], BYTES: [string, string] = ["Accept-Ranges", "bytes"];
const film: Page = { headers: [MKV, BYTES, ["Server", "Kestrel"], ["X-Response-Time-ms", "3"], ["Set-Cookie", "a=b"]], n: 5000 };
const part = (from: number, to: number): Page => ({ status: 206, headers: [MKV, BYTES, ["Content-Range", `bytes ${from}-${to}/5000`]], n: to - from + 1 });
const J = (name: string, page: Page | null, more: Partial<Case> = {}): Case => S(`Jellyfin: ${name}`, 100, { ...(page ? { pages: { [video(100)]: page } } : {}), ...more });
const T_TS: [string, string] = ["Content-Type", "video/mp2t"], HLS: [string, string] = ["Content-Type", "application/x-mpegURL"];
const relayed: Case[] = [
  J("a file whole", film), J("HEAD", film, { method: "HEAD" }), J("a range", { ...film, when: { "bytes=100-199": part(100, 199) } }, R("bytes=100-199")), J("a range, HEAD", { ...film, when: { "bytes=100-199": part(100, 199) } }, { method: "HEAD", ...R("bytes=100-199") }), J("a range it ignores", film, R("bytes=100-199")), J("past the end", { ...film, when: { "bytes=9000-": { status: 416, headers: [["Content-Range", "bytes */5000"]], n: 0 } } }, R("bytes=9000-")), J("416 without a size", { status: 416, n: 0 }, R("bytes=9000-")),
  J("in chunks", { ...film, frame: "chunked" }), J("no type", { n: 500 }), S("Jellyfin: no type, mp4", 101, { pages: { [video(101)]: { n: 500 } } }), S("Jellyfin: no type at all", 102, { pages: { [video(102)]: { n: 500 } } }), J("with an origin", film, { headers: ORIGIN }), J("slow", { ...film, wait: 700 }), J("cut", { ...film, frame: "cut" }), J("gone", null), ...[204, 400, 401, 403, 500, 503].map((status) => J(`status ${status}`, status === 204 ? { status } : { status, headers: [["Content-Type", "text/html"]], text: "<b>Kestrel</b>" })),
  J("JSON", { headers: [["Content-Type", "application/json"]], text: '{"Id":"1"}' }), J("sends us elsewhere", { status: 302, headers: [["Location", "http://192.168.1.9/x"]], n: 0 }), J("not HTTP at all", { frame: "none" }), J("down", film, { jf: "down" }), J("not set up", film, { jf: "off" }), J("a page for a film", { headers: [["Content-Type", "text/html"]], n: 50 }),
  S("Jellyfin: ids that are none", 103), S("Jellyfin: ids with dashes", 104, { pages: { [`/Videos/${DASHED}/stream?static=true&mediaSourceId=${jid(5)}`]: film } }), J("a foreign token", film, { how: "foreign" }),
];

const master = (id: number) => `/Videos/${jid(id)}/master.m3u8?MediaSourceId=${jid(id + 1000)}&DeviceId=portalcast-server&PlaySessionId=SESSION&VideoCodec=h264&AudioCodec=aac&MaxAudioChannels=2&TranscodingMaxAudioChannels=2&SegmentContainer=ts&BreakOnNonKeyFrames=false`;
const list = (name: string, text: string | Page, more: Partial<Case> = {}): Case => ({ name: `playlist: ${name}`, path: "/api/local/jf/master.m3u8", resource: "local:100", pages: { [master(100)]: typeof text === "string" ? { headers: [HLS], text } : text }, ...more });
/** `p` as a playlist would name it, signed for the link; `sign`: "none", or the part it is signed for instead. */
const P = (name: string, p: string | undefined, page: Page | null, more: Partial<Case> = {}): Case => ({ name: `part: ${name}`, path: "/api/local/jf/part", resource: "local:100", p, ...(page ? { pages: { [`/Videos/${jid(100)}/${p}`]: page } } : {}), ...more });
const MASTER = "#EXTM3U\r\n#EXT-X-STREAM-INF:BANDWIDTH=1000,CODECS=\"avc1\"\r\nmain.m3u8?MediaSourceId=1&a=b%20c\r\n";
const SOURCE = jid(1100);
const lists: Case[] = [
  list("a master", MASTER), list("HEAD", MASTER, { method: "HEAD" }), list("a range", MASTER, R("bytes=0-6")), list("long, gzip accepted", MASTER + "#EXTINF:6,\nhls1/main/0.ts?x=1\n".repeat(60), { headers: { ...GZ, ...ORIGIN } }), list("a byte order mark, no last line end", "\ufeff#EXTM3U\n  main.m3u8  \n\n\t\nx y.ts\n#EXTINF:1\r"),
  list("addresses inside tags", '#EXTM3U\n#EXT-X-MAP:URI="hls1/main/-1.mp4?a=1"\n#EXT-X-KEY:METHOD=AES-128,URI="hls1/main/2.ts",X="URI="\n#EXT-X-KEY:METHOD=AES-128,URI="k/1"\n#EXT-X-MEDIA:URI="",NAME="none"\n'),
  list("what may not be asked for", "#EXTM3U\n/Users\n//evil.invalid/a.ts\nhttp://evil.invalid/a.ts\n../../Users/Me\na/../b.ts\n%2e%2e/x\nhls1/main/0.ts?q=%2F,:+\n?x=1\nmain.m3u8?b#c\nstream.mp4?VideoCodec=h264\nlive.m3u8\n"),
  list("its own address in a tag", '#EXTM3U\n#EXT-X-MEDIA:TYPE=SUBTITLES,URI="http://jellyfin.invalid:8096/Videos/1/s.m3u8"\n# made by jellyfin.invalid:8096\nmain.m3u8\n'),
  list("its key in an address", '#EXTM3U\n#EXT-X-MEDIA:TYPE=SUBTITLES,URI="1/Subtitles/3/subtitles.m3u8?SegmentLength=30&api_key=APIWORD"\n#EXT-X-MEDIA:TYPE=SUBTITLES,URI="2/s.m3u8?ApiKey=APIWORD"\nmain.m3u8\n#APIWORD\n'),
  list("nothing in it", ""), list("slow", { headers: [HLS], text: MASTER, wait: 700 }), list("status 500", { status: 500, text: "x" }), list("status 404", { status: 404, text: "x" }), list("sends us elsewhere", { status: 301, headers: [["Location", "/x"]], n: 0 }), list("not HTTP at all", { frame: "none" }), list("down", MASTER, { jf: "down" }), list("not set up", MASTER, { jf: "off" }), list("a foreign token", MASTER, { how: "foreign" }), list("of a file in a folder", MASTER, { resource: "local:1" }), list("of a file that is gone", MASTER, { resource: "local:999" }),
  list("JSON", { headers: [["Content-Type", "application/json"]], text: '{"Error":1}' }), list("a page", { headers: [HLS], text: "<html>" }),
  P("a playlist", "main.m3u8?MediaSourceId=1&a=b%20c", { headers: [HLS], text: "#EXTM3U\n#EXTINF:6,\nhls1/main/0.ts?a=1\n#EXT-X-ENDLIST\n" }), P("a segment", "hls1/main/0.ts?a=1", { headers: [T_TS], n: 4000 }), P("a segment without a type", "hls1/main/1.ts", { n: 4000 }), P("a segment, HEAD", "hls1/main/0.ts?a=1", { headers: [T_TS], n: 4000 }, { method: "HEAD" }), P("a segment, a range", "hls1/main/0.ts?a=1", { headers: [T_TS], n: 4000 }, R("bytes=5-9")), P("a segment in chunks", "hls1/main/0.ts?a=1", { headers: [T_TS], n: 40_000, frame: "chunked" }), P("the start of a segment", "hls1/main/-1.mp4?a=1", { headers: [["Content-Type", "video/mp4"]], n: 40 }),
  P("a subtitle's playlist", `${SOURCE}/Subtitles/3/subtitles.m3u8?SegmentLength=30`, { headers: [HLS], text: "#EXTM3U\n#EXTINF:30,\nstream.vtt?StartPositionTicks=0&api_key=APIWORD\n../x.vtt\n#EXT-X-ENDLIST\n" }), P("a subtitle's part", `${SOURCE}/Subtitles/3/stream.vtt?StartPositionTicks=0`, { headers: [VTT], text: "WEBVTT\n" }), P("another file's subtitle", `${jid(7)}/Subtitles/3/stream.vtt`, null),
  P("JSON", "hls1/main/0.ts", { headers: [["Content-Type", "application/json; charset=utf-8"]], text: '{"Id":"1"}' }), P("a playlist that is JSON", "main.m3u8", { headers: [HLS], text: '{"Id":"1"}' }),
  P("not signed", "main.m3u8", null, { sign: "none" }), P("signed for another", "main.m3u8?VideoCodec=hevc", null, { sign: "main.m3u8?VideoCodec=h264" }), P("a conversion of one's own", "stream.mp4?VideoCodec=h264&VideoBitrate=1", null), P("the first playlist again", "master.m3u8?VideoCodec=h264", null), P("not signed, a foreign token", "main.m3u8", null, { sign: "none", how: "foreign" }),
  P("gone", "hls1/main/9.ts", null), P("a playlist that fails", "main.m3u8", { status: 500, text: "x" }), P("down", "hls1/main/0.ts", null, { jf: "down" }), P("none named", undefined, null), P("outside", "../../Users", null), P("an address", "http://evil.invalid/a.ts", null), P("from the root", "/Users", null), P("two slashes", "hls1//main/1.ts", null), P("a line end", "main.m3u8\nx", null, { left: "shape" }), P("two named", "main.m3u8", null, { more: "&p=main.m3u8", left: "shape" }), P("a foreign token", "hls1/main/0.ts", null, { how: "foreign" }), P("of a file in a folder", "hls1/main/0.ts", null, { resource: "local:1" }),
];
const fallback: Case[] = [
  { name: "fallback: the playlist", path: "/api/local/hls/index.m3u8", resource: "local:1", left: "ffmpeg" }, { name: "fallback: a segment", path: "/api/local/hls/seg.ts", resource: "local:1", more: "&i=0", left: "ffmpeg" }, { name: "fallback: a foreign token", path: "/api/local/hls/seg.ts", resource: "local:1", how: "foreign", left: "ffmpeg" },
  { name: "fallback: a file out of the library", path: "/api/local/hls/index.m3u8", resource: "local:9" },
];

const A = (name: string, a: string, more: Partial<Case> = {}): Case => ({ name: name === "gone" ? NO_PICTURE : `picture: ${name}`, a, ...more });
const image = (id: number, kind: string, w = "") => `/Items/${jid(id)}/Images/${kind}${w ? `?maxWidth=${w}&quality=90` : ""}`;
const JPG: [string, string] = ["Content-Type", "image/jpeg"];
/** 900 bytes each that begin as such a picture does: Rust tells the type of a kept copy by them. */
const WEBP = Buffer.concat([Buffer.from("RIFF\x24\0\0\0WEBPVP8 ", "latin1"), Buffer.alloc(884)]).toString("base64");
const PNG = Buffer.concat([Buffer.from("\x89PNG\r\n\x1a\n\0\0\0\rIHDR", "latin1"), Buffer.alloc(884)]).toString("base64");
const NO_PICTURE_THERE = { why: "a picture is all that is kept", like: "picture: Jellyfin's, down" };
/** Copies made before, in the image cache. */
const scaledCopies = [{ a: "1.poster.5", w: 342, n: 700 }, { a: "f22.still.7", w: 780, n: 710 }, { a: "cmovie_77.poster.1", w: 1280, n: 720 }, { a: "2.poster.5", w: 342, n: 730 }, { a: "2.logo.5", w: 342, n: 740 }];
const pictures: Case[] = [
  A("a poster", "1.poster.5"), A("a backdrop", "1.backdrop.5"), A("a logo", "1.logo.5"), A("another version", "1.poster.6"), A("HEAD", "1.poster.5", { method: "HEAD" }), A("a range", "1.poster.5", R("bytes=0-9")), A("with an origin, gzip accepted", "1.poster.5", { headers: { ...ORIGIN, ...GZ } }), A("asked again", "1.poster.5", { headers: { "if-none-match": "*", "if-modified-since": "Tue, 22 Dec 2026 10:00:00 GMT" } }),
  A("no still of a title", "1.still.5"), A("gone", "2.poster.5"), A("a kind not sent", "2.backdrop.5"), A("out of the library", "2.logo.5"), A("a title without any", "3.poster.5"), A("behind a link out of the library", "4.poster.5"), A("behind a link inside it", "7.poster.5"), A("of a folder above the library", "5.poster.5"), A("a name that is a number", "6.poster.5", { left: "odd_value" }), A("a title that is gone", "999.poster.5"),
  A("an episode", "f22.still.7"), A("an episode, a path of Windows", "f23.still.7", { posix: NO_PICTURE }), A("an episode, out of the library", "f24.still.7"), A("an episode without one", "f25.still.7"), A("an episode that is gone", "f999.still.7"),
  A("chosen", "cmovie_77.poster.1"), A("chosen, a logo", "cmovie_77.logo.1"), A("chosen, a GIF", "cmovie_77.backdrop.1"), A("chosen for another version of it", "cmovie_78.poster.1"), A("chosen, none", "cmovie_79.poster.1"), A("chosen, text in text", "cseries_5-a.poster.1"), A("chosen, out of its folder", "cmovie_80.poster.1"), A("chosen, a chain to nothing", "cmovie_81.poster.1"), A("chosen, unknown", "cmovie_404.poster.1"), A("chosen, no such kind", "cmovie_77.still.1"),
  A("small, made before", "1.poster.5", { query: "w=342" }), A("780, made before", "f22.still.7", { query: "w=780" }), A("1280, chosen, made before", "cmovie_77.poster.1", { query: "w=1280" }), A("small, not made", "1.poster.5", { query: "w=780" }), A("small, not made, chosen", "cmovie_78.poster.1", { query: "w=342" }), A("another width", "1.poster.5", { query: "w=500" }), A("no width", "1.poster.5", { query: "w=" }), A("a width in words", "1.poster.5", { query: "w=small" }), A("a width of another form", "1.poster.5", { query: "w=%20342.0" }), A("0x156", "1.poster.5", { query: "w=0x156", left: "shape" }), A("two widths", "1.poster.5", { query: "w=342&w=780", left: "shape" }), A("small, not made, gone", "2.poster.6", { query: "w=342" }), A("small, not made, out of the library", "2.logo.6", { query: "w=342" }),
  A("small, made before, the file is gone", "2.poster.5", { query: "w=342", rust: { why: "the copy is there: the library's disk is not woken for it", like: "picture: small, made before", n: 730 } }), A("small, made before, HEAD", "1.poster.5", { query: "w=342", method: "HEAD" }),
  A("not signed", "1.poster.5", { s: "" }), A("signed wrongly", "1.poster.5", { s: "AAAAAAAAAAAAAAAAAAAAAA" }), A("the signature of another", "1.poster.5", { s: "of 1.logo.5" }), A("the signature of another version", "1.poster.7", { s: "of 1.poster.5" }), A("a signature with more behind it", "1.poster.5", { s: "of 1.poster.5 and x" }), A("a signature that is not ASCII", "1.poster.5", { s: "é" }), A("an address of no kind", "1.fanart.5"), A("an address with dots", "../1.poster.5"), A("an address with a path", "cmovie_../x.poster.1"), A("an address with a line end", "1.poster.5\n", { left: "shape" }), A("two addresses", "1.poster.5", { query: "a=1.logo.5", left: "shape" }), A("no address", "", { s: "" }),
  A("Jellyfin's poster", "10.poster.9", { pages: { [image(0xb0, "Primary")]: { headers: [JPG, ["Cache-Control", "private"], ["ETag", '"x"'], ["Last-Modified", "Tue, 22 Dec 2026 10:00:00 GMT"]], n: 900 } } }), A("Jellyfin's backdrop, small", "10.backdrop.9", { query: "w=780", pages: { [image(0xb0, "Backdrop/0", "780")]: { headers: [["Content-Type", "image/webp"]], b64: WEBP } } }), A("Jellyfin's logo", "10.logo.9", { query: "w=342", pages: { [image(0xb0, "Logo", "342")]: { headers: [["Content-Type", "image/png"]], b64: PNG } } }), A("Jellyfin's, 1280", "10.poster.9", { query: "w=1280", pages: { [image(0xb0, "Primary", "1280")]: { headers: [JPG], n: 900 } } }), A("Jellyfin's, a range", "10.poster.9", { ...R("bytes=0-9"), pages: { [image(0xb0, "Primary")]: { headers: [JPG], n: 900 } } }), A("Jellyfin's, HEAD", "10.poster.9", { method: "HEAD", pages: { [image(0xb0, "Primary")]: { headers: [JPG], n: 900 } } }), A("Jellyfin's, no type", "10.poster.9", { pages: { [image(0xb0, "Primary")]: { n: 900 } } }),
  A("Jellyfin's, a drawing", "10.logo.9", { pages: { [image(0xb0, "Logo")]: { headers: [["Content-Type", "image/svg+xml"]], text: "<svg xmlns='http://www.w3.org/2000/svg'/>" } } }), A("Jellyfin's, a page", "10.poster.9", { rust: NO_PICTURE_THERE, pages: { [image(0xb0, "Primary")]: { headers: [["Content-Type", "text/html"]], n: 90 } } }), A("Jellyfin's, JSON", "10.poster.9", { rust: NO_PICTURE_THERE, pages: { [image(0xb0, "Primary")]: { headers: [["Content-Type", "text/json"]], text: "{}" } } }),
  A("Jellyfin's, gone there", "10.poster.9", { pages: {} }), A("Jellyfin's, down", "10.poster.9", { jf: "down" }), A("Jellyfin's, off", "10.poster.9", { jf: "off" }), A("Jellyfin's, slow", "10.poster.9", { pages: { [image(0xb0, "Primary")]: { headers: [JPG], n: 900, wait: 700 } } }), A("Jellyfin's, none of this kind", "11.logo.9"), A("Jellyfin's, no id", "12.poster.9"), A("Jellyfin's still", "f105.still.0", { pages: { [image(105, "Primary")]: { headers: [JPG], n: 910 } } }), A("Jellyfin's still, small", "f105.still.0", { query: "w=342", pages: { [image(105, "Primary", "342")]: { headers: [JPG], n: 910 } } }), A("Jellyfin's, an episode without one", "f106.still.0"), A("packed by Jellyfin", "10.poster.9", { left: "encoding", pages: { [image(0xb0, "Primary")]: { headers: [JPG, ["Content-Encoding", "br"]], b64: zlib.brotliCompressSync("x").toString("base64") } } }),
];

const ME = { userId: 12, email: "viewer@example.org" }, HIM = { userId: 13, email: "other@example.org" };
const L = (name: string, id: number, more: Partial<Case> = {}): Case => ({ name: `link: ${name}`, link: `id=LF${id}&title=${encodeURIComponent("Ärger – 映画 · 1")}`, viewer: HIM, ...more });
const me = (page: Page): Record<string, Page> => ({ "/Users/Me": page });
const OK = me({ headers: [["Content-Type", "application/json"]], text: "{}" });
const audio = (codec: string, more: object = {}) => ({ index: 1, codec, ...more });
const probed = (id: number, v: string | null, tracks: unknown, more: Row = {}) => file(id, `${AMBER}/${AMBER}.mkv`, { videoCodec: v, audioTracks: tracks === null ? null : JSON.stringify(tracks), probedAt: "2026-01-02 10:00:00.000 +00:00", container: "matroska", ...more });
probed(200, "h264", [audio("aac")]); probed(201, "h264", [audio("AC3")]); probed(202, "h264", [audio("aac"), audio("dts", { default: true })]); probed(203, "hevc", [audio("dts")]); probed(204, "h264", [audio("dts")], { probedAt: null }); probed(205, "h264", [audio("dts")], { probeError: "x" }); probed(206, "h264", null); probed(207, "h264", [], { container: "MPEGTS" }); probed(208, "h264", [audio("aac")], { relPath: "kinds/v.avi" }); probed(209, "h264", [{ index: 1 }]); probed(210, "h264", null, { missingSince: "2026-01-02 10:00:00.000 +00:00" }); probed(211, "h264", null, { itemId: 5, episode: 0 });
jf(220, { videoCodec: "h264", audioTracks: JSON.stringify([audio("aac")]) }); jf(221, { videoCodec: "hevc", audioTracks: JSON.stringify([audio("aac")]) }); jf(222, { videoCodec: "av1", audioTracks: JSON.stringify([audio("eac3", { default: 0 }), audio("aac", { default: true })]) }); jf(223, { videoCodec: "vp9", audioTracks: JSON.stringify([audio("truehd")]) }); jf(224, { videoCodec: null, container: "avi" }); jf(225, { relPath: "x/y", videoCodec: "h264" }); jf(226, { videoCodec: "h264", container: null, episode: 4 });
const web = (id: number) => ({ link: `id=LF${id}&client=web&title=T` });
const HTTPS = { "x-forwarded-proto": "https", "x-forwarded-host": "play.example.org" };
const mine = (name: string, id: number, more: Partial<Case> = {}) => L(`own login: ${name}`, id, { viewer: ME, pages: OK, ...more });
const linkCases: Case[] = [
  L("the TV", 200), L("the TV, sound a browser cannot play", 201), ...[200, 201, 202, 203, 204, 205, 206, 207, 208, 209].map((id) => L(`the web, file ${id}`, id, web(id))), L("the web, no fallback", 201, { ...web(201), set: { browserFallback: false } }), L("an episode", 211), L("no title", 200, { link: "id=LF200" }), L("an empty title", 200, { link: "id=LF200&title=&itemId=L1&itemType=movie&category=local" }), L("gone", 7), L("out of the library", 9), L("a link out of the library", 10), L("of a library that is gone", 19), L("of a disk that is not here", 21), L("behind a link inside the library", 11), L("marked missing", 210), L("a row that is gone", 9999), L("zeros before the number", 200, { link: "id=LF0200&title=T" }), L("a number too long", 200, { link: "id=LF99999999999999999999&title=T", left: "odd_id" }), L("a title twice", 200, { link: "id=LF200&title=a&title=b", left: "shape" }), L("a client twice", 200, { link: "id=LF200&title=a&client=web&client=tv", left: "shape" }), L("to download", 200, { link: "id=LF200&download=1", left: "download" }), L("a range", 200, { headers: { range: "bytes=0-1" }, left: "range" }), L("a viewer without an email", 200, { viewer: { userId: 13 } }),
  L("Jellyfin's, no login there", 220), ...[220, 221, 222, 223, 224, 225, 226].map((id) => L(`Jellyfin's, the web, file ${id}`, id, web(id))), L("Jellyfin's, the web, no fallback", 221, { ...web(221), set: { browserFallback: false } }), L("Jellyfin's, not set up", 220, { jf: "off" }),
  mine("the TV", 220), mine("the web", 220, web(220)), mine("the web, to be converted", 221, web(221)), mine("the web by https", 220, { ...web(220), headers: HTTPS }), mine("the TV by https", 220, { headers: HTTPS }), mine("the web by https, Jellyfin too", 221, { ...web(221), headers: HTTPS, set: { jellyfinAppUrl: "https://media.example.org/jf//" } }), mine("an address for apps", 220, { set: { jellyfinAppUrl: " http://media.example.org:8096/ " } }), mine("switched off", 220, { set: { jellyfinDirectStreams: false } }), mine("no ids", 225), mine("a file in a folder", 200), mine("no longer valid", 220, { pages: me({ status: 401, n: 0 }) }), mine("Jellyfin is ill", 220, { pages: me({ status: 503, n: 0 }) }), mine("sent elsewhere", 220, { pages: me({ status: 302, headers: [["Location", "/web"]], n: 0 }) }), mine("Jellyfin down", 220, { jf: "down" }), mine("sealed with another secret", 220, { viewer: { userId: 14, email: "third@example.org" } }), mine("a login of an odd form", 220, { viewer: { userId: 15, email: "fourth@example.org" } }),
];

const cases: Case[] = [...streams, ...subtitles, ...relayed, ...lists, ...fallback, ...pictures, ...linkCases];

async function main() {
  const at = (p: string) => path.join(LIB, p);
  for (const f of files) {
    fs.mkdirSync(path.dirname(at(f.path)), { recursive: true });
    if (f.sparse) {
      const fd = fs.openSync(at(f.path), "w");
      if (process.platform === "win32") execFileSync("fsutil", ["sparse", "setflag", at(f.path)]);
      fs.ftruncateSync(fd, f.sparse);
      fs.writeSync(fd, pattern(f.sparse - f.mark!), 0, undefined, f.mark!);
      fs.closeSync(fd);
    } else fs.writeFileSync(at(f.path), f.text !== undefined ? f.text : f.b64 !== undefined ? Buffer.from(f.b64, "base64") : pattern(f.n!));
  }
  for (const l of links) fs.symlinkSync(at(l.to), at(l.path), "junction");

  let pages: Record<string, Page> = {};
  let asked: { asked: string; headers: Record<string, string> }[] = [];
  const later = (ms: number) => new Promise((r) => setTimeout(r, ms));
  const stub = http.createServer(async (req, res) => {
    const target = named(req.url!), page0 = pages[target] ?? { status: 404, text: "no such page" };
    const headers: Record<string, string> = {};
    for (const [k, v] of Object.entries(req.headers)) if (["authorization", "x-emby-token", "accept", "range", "host"].includes(k)) headers[k] = named(String(v));
    asked.push({ asked: `${req.method} ${target}`, headers });
    const page = (req.headers.range && page0.when?.[req.headers.range]) || page0;
    if (page.wait) await later(page.wait);
    if (page.frame === "none") return void req.socket.destroy();
    const body = page.text !== undefined ? Buffer.from(page.text.replaceAll("APIWORD", KEY).replaceAll("jellyfin.invalid:8096", `127.0.0.1:${port}`)) : page.b64 !== undefined ? Buffer.from(page.b64, "base64") : pattern(page.n ?? 0);
    const status = page.status ?? 200;
    res.sendDate = false;
    res.writeHead(status, [...(page.headers ?? []), ...(page.frame === "chunked" || status === 204 ? [] : [["Content-Length", String(body.length + (page.frame === "cut" ? 100 : 0))]])].flat());
    if (req.method === "HEAD") return void res.end();
    if (page.frame === "cut") { res.write(body); setTimeout(() => req.socket.destroy(), 30); return; }
    if (page.frame === "chunked") for (let i = 0; i < body.length; i += 16384) res.write(body.subarray(i, i + 16384));
    res.end(page.frame === "chunked" ? undefined : body);
  });
  await new Promise<void>((done) => stub.listen(0, "127.0.0.1", done));
  const port = (stub.address() as AddressInfo).port;
  let session = "none", token = "none";
  function named(text: string): string {
    return text.replaceAll(`127.0.0.1:${port}`, "jellyfin.invalid:8096").replaceAll(KEY, "APIWORD").replaceAll(LOGIN, "LOGIN").replaceAll(session, "SESSION").replaceAll(token, "TOKEN");
  }

  const { initDB } = await import("../../../src/db");
  await initDB();
  const Hapi = await import("@hapi/hapi");
  const { serverConfig } = await import("../../../src/config/server");
  const { saveSetting, resetSetting } = await import("../../../src/config/settings");
  const { registerSecurityHeaders } = await import("../../../src/infra/webApp");
  const { registerHttpCaching } = await import("../../../src/infra/httpCaching");
  const { localStreamRoutes } = await import("../../../src/routes/library/stream");
  const { movieRoutes } = await import("../../../src/routes/stalkerV2/movies");
  const { createJWT } = await import("../../../src/auth/jwt");
  const { encryptSecret } = await import("../../../src/auth/crypto");
  const { partSignature } = await import("../../../src/content/library/jellyfinParts");
  const { artUrl, artMarker } = await import("../../../src/content/library/art");
  const tokens = await import("../../../src/services/StreamTokens");
  const { streamTracker } = await import("../../../src/services/StreamTracker");
  const { SecurityEvent } = await import("../../../src/models/SecurityEvent");
  const { LocalItem } = await import("../../../src/models/LocalItem");
  const db = LocalItem.sequelize!;

  const stranger = crypto.createCipheriv("aes-256-gcm", crypto.randomBytes(32), crypto.randomBytes(12));
  const foreign = Buffer.concat([crypto.randomBytes(12), stranger.update(LOGIN, "utf-8"), stranger.final(), stranger.getAuthTag()]).toString("base64");
  const tables: Record<string, Row[]> = {
    libraries: [{ id: 1, name: "Films", kind: "movies", source: null, folders: JSON.stringify([FILMS, "$LIB/moved"]) }, { id: 2, name: "Shows", kind: "series", source: "folders", folders: JSON.stringify([SHOWS]) }, { id: 3, name: "There", kind: "movies", source: "jellyfin", folders: JSON.stringify([jid(1)]) }],
    local_items: items, media_files: media, content_meta: content.map((c) => ({ type: "movie", name: "x", ...c })),
    users: [{ id: 12, email: "viewer@example.org", jellyfinTokenEnc: encryptSecret(LOGIN) }, { id: 13, email: "other@example.org", jellyfinTokenEnc: null }, { id: 14, email: "third@example.org", jellyfinTokenEnc: foreign }, { id: 15, email: "fourth@example.org", jellyfinTokenEnc: encryptSecret("a b c d e f g h") }],
  };
  const real = (v: unknown) => typeof v === "string" ? v.replaceAll("$LIB", v.startsWith("[") ? JSON.stringify(LIB).slice(1, -1) : LIB) : v;
  for (const [table, rows] of Object.entries(tables)) {
    for (const row of rows) {
      const full = { createdAt: "2026-01-01 10:00:00.000 +00:00", updatedAt: "2026-01-01 10:00:00.000 +00:00", ...row };
      const names = Object.keys(full);
      await db.query(`INSERT INTO \`${table}\` (${names.map((k) => `\`${k}\``).join(",")}) VALUES (${names.map(() => "?").join(",")})`, { replacements: Object.values(full).map(real) });
    }
  }

  const signed = (a: string) => { const m = /^(.*)\.([^.]*)\.([^.]*)$/s.exec(a)!; return new URL(artUrl(artMarker(m[1], m[2] as any, m[3] as any)), "http://x").searchParams.get("s")!; };
  const copies = scaledCopies.map((c) => {
    const name = `${sha1(`${c.a}.${signed(c.a)}|${c.w}`)}.jpg`;
    const place = `local/${name.slice(0, 2)}/${name}`;
    fs.mkdirSync(path.dirname(path.join(TMP, "cache", place)), { recursive: true });
    fs.writeFileSync(path.join(TMP, "cache", place), pattern(c.n));
    return { place, n: c.n };
  });
  await saveSetting("customArtFolder", path.join(LIB, "custom"));
  await saveSetting("imageCacheFolder", path.join(TMP, "cache"));
  await saveSetting("jellyfinApiKey", KEY);

  const server = Hapi.server({ routes: serverConfig.routes, host: "127.0.0.1", port: 0 });
  server.route([...localStreamRoutes, ...movieRoutes.filter((r) => r.path === "/api/v2/movie-link")]);
  registerHttpCaching(server);
  registerSecurityHeaders(server);
  await server.start();
  const appPort = server.info.port as number;

  interface Answer { status: number; headers: Record<string, string>; stamped: boolean; body: Buffer; whole: boolean }
  const ask = (method: string, url: string, headers: Record<string, string>, between?: () => void) => new Promise<Answer>((resolve, reject) => {
    const req = http.request({ host: "127.0.0.1", port: appPort, method, path: url, headers, agent: false }, (res) => {
      const chunks: Buffer[] = [];
      let first = true;
      res.on("data", (c) => {
        chunks.push(c);
        if (first && between) { res.pause(); setTimeout(() => { between(); res.resume(); }, 300); }
        first = false;
      });
      // A body that ends early leaves the connection open: the app gives up.
      res.setTimeout(3000, () => res.destroy());
      res.on("error", () => undefined);
      res.on("close", () => {
        const out: Record<string, string> = {};
        let stamped = false;
        for (const [k, v] of Object.entries(res.headers)) {
          if (["connection", "keep-alive", "transfer-encoding", "date"].includes(k)) continue;
          if (["x-iptv", "x-catalog-version", "x-home-version"].includes(k)) stamped = true; else out[k] = String(v);
        }
        resolve({ status: res.statusCode!, headers: out, stamped, body: Buffer.concat(chunks), whole: res.complete });
      });
    });
    req.on("error", reject);
    req.end();
  });

  const written = (answer: Answer) => {
    const body = answer.headers["content-encoding"] === "gzip" ? zlib.gunzipSync(answer.body) : answer.body;
    const isText = /json|text|mpegurl/.test(answer.headers["content-type"] ?? "") && !answer.headers["content-range"] && body.length < 20_000 && !body.includes(0);
    // The stand-in's address is written longer than it was sent.
    const addresses = isText ? body.toString("utf8").split(`127.0.0.1:${port}`).length - 1 : 0;
    if (addresses) answer.headers["content-length"] = String(Number(answer.headers["content-length"]) + addresses * ("jellyfin.invalid:8096".length - `127.0.0.1:${port}`.length));
    return { status: answer.status, headers: answer.headers, stamped: answer.stamped, whole: answer.whole, length: body.length, ...(isText ? { text: named(body.toString("utf8")).replace(/(&p=[^&"\n]*&s=)[\w-]{22}/g, "$1SIGN") } : { sha1: sha1(body) }) };
  };

  const out: string[] = [];
  let left = 0, viewers = 100;
  const seen = new Set<string>();
  for (const c of cases) {
    if (seen.has(c.name)) throw new Error(`twice: ${c.name}`);
    seen.add(c.name);
    const { path: route, resource, p, sign, how, more, meta, a, s, query, link, viewer, set, pages: own, ...rest } = c;
    const kind = c.link !== undefined ? { link, viewer, ...(set ? { set } : {}) } : a !== undefined ? { a, ...(s !== undefined ? { s } : {}), ...(query ? { query } : {}) } : { path: route, resource, ...(p !== undefined ? { p } : {}), ...(sign ? { sign } : {}), ...(how ? { how } : {}), ...(more ? { more } : {}), ...(meta ? { meta } : {}) };
    const about = { ...rest, ...kind, ...(own ? { pages: own } : {}) };
    if (c.left) { left++; out.push(JSON.stringify(about)); continue; }
    pages = own ?? {};
    asked = [];
    session = token = "none";
    await saveSetting("jellyfinUrl", c.jf === "off" ? "" : c.jf === "down" ? "http://127.0.0.1:1" : `http://127.0.0.1:${port}/`);
    for (const [k, v] of Object.entries(set ?? {})) await saveSetting(k, v);
    (streamTracker as any).sessions.clear();
    const events = Number(await SecurityEvent.count());
    let url: string, headers = c.headers ?? {};
    if (link !== undefined) {
      // Each asks as a viewer of its own: Node keeps what it learned of a login for ten minutes.
      const [row] = (await db.query(`SELECT email, jellyfinTokenEnc FROM users WHERE id = ${viewer!.userId}`))[0] as any[];
      const id = ++viewers;
      await db.query("INSERT INTO users (id, jellyfinTokenEnc, createdAt, updatedAt) VALUES (?, ?, '', '')", { replacements: [id, row.jellyfinTokenEnc] });
      url = `/api/v2/movie-link?${link}`;
      headers = { ...headers, authorization: `Bearer ${createJWT({ ...viewer, userId: id } as any)}` };
    } else if (a !== undefined) {
      const sig = s === undefined ? signed(a || "x.y.z") : s.startsWith("of ") ? signed(s.slice(3).split(" ")[0]) + (s.endsWith("x") ? "x" : "") : s;
      url = `/api/images/local?a=${encodeURIComponent(a)}&s=${encodeURIComponent(sig)}${query ? `&${query}` : ""}`;
    } else {
      token = tokens.mintStreamToken(resource!, "viewer@example.org", undefined, { kind: "movie", label: "The Film", category: "My Library", itemType: "movie", itemId: "L1", hideable: false, ...meta } as any);
      const held = tokens.heldToken(token)!;
      if (how === "foreign") held.firstIp = "203.0.113.77";
      if (how === "ended") held.lastSeen = 0;
      session = sha1(token).slice(0, 32);
      const part = p === undefined ? "" : `&p=${encodeURIComponent(p)}${sign === "none" ? "" : `&s=${partSignature(token, sign ?? p)}`}`;
      url = `${route}?t=${token}${part}${more ?? ""}`;
    }
    const answer = await ask(c.method ?? "GET", url, headers);
    for (let i = 0; i < 40 && how === "foreign" && Number(await SecurityEvent.count()) === events; i++) await later(50);
    // Nothing is recorded for a link that was made here: long enough to be sure.
    if (route === "/api/local/stream" && answer.status === 403 && how !== "foreign") await later(200);
    const fresh = (await SecurityEvent.findAll({ offset: events, limit: 10, order: [["id", "ASC"]], raw: true })) as any[];
    let minted: object | undefined;
    if (link !== undefined) {
      const id = /[?&]t=([0-9a-f]{32})/.exec(answer.body.toString())?.[1];
      if (id) {
        const { createdAt, lastSeen, firstIp, attemptId, ...held } = tokens.heldToken(id)!;
        token = id;
        session = sha1(id).slice(0, 32);
        minted = { ...held, userLabel: String((held as any).userLabel).replace(/^user:\d+$/, "user:ID") };
      }
    }
    for (const k of Object.keys(set ?? {})) await resetSetting(k);
    out.push(JSON.stringify({
      ...about, answer: written(answer), ...(asked.length ? { asked: asked.map((q) => ({ ...q, asked: named(q.asked) })) } : {}), ...(minted ? { minted } : {}),
      touches: streamTracker.list().map((t) => ({ type: t.type, ip: t.ip, resource: t.resource, user: t.user, kind: t.kind, label: t.label, category: t.category })),
      ...(fresh.length ? { events: fresh.map((e) => ({ kind: e.kind, path: e.path, detail: e.detail })) } : {}),
    }));
  }

  // A file that changes while it is sent, to an app that reads its first bytes and waits.
  const changes: object[] = [];
  const LONG = 24 * 1024 * 1024, old = pattern(251 * 4096);
  const film = (byte?: number) => byte === undefined ? Buffer.concat(Array(Math.ceil(LONG / old.length)).fill(old)).subarray(0, LONG) : Buffer.alloc(LONG, byte);
  const long = at("films/changes.mkv");
  await db.query(`INSERT INTO media_files (id, itemId, libraryId, root, relPath, createdAt, updatedAt) VALUES (300, 1, 1, ?, 'changes.mkv', '', '')`, { replacements: [path.join(LIB, "films")] });
  for (const [name, change] of [["shorter", () => fs.truncateSync(long, 1024)], ["longer", () => fs.appendFileSync(long, "more")], ["another in its place", () => { fs.writeFileSync(`${long}.new`, film(7)); fs.renameSync(`${long}.new`, long); }], ["removed", () => fs.rmSync(long)]] as [string, () => void][]) {
    fs.writeFileSync(long, film());
    const t = tokens.mintStreamToken("local:300", "viewer@example.org", undefined, {});
    let done = "done";
    const answer = await ask("GET", `/api/local/stream?t=${t}`, {}, () => { try { change(); } catch (e: any) { done = e.code; } });
    changes.push({ name, done, status: answer.status, said: Number(answer.headers["content-length"]), whole: answer.whole, old: answer.whole && answer.body.equals(film()) });
    await later(100);
  }

  // The same on both sides, for a link and a part each.
  const signs = ["main.m3u8", "hls1/main/0.ts?a=%2F&b=1"].map((p) => { const t = random(); return [t, p, partSignature(t, p)]; });
  // Beside the table: the secrets scan takes the column's name for a leak.
  const logins = tables.users.map(({ id, jellyfinTokenEnc }) => [id, jellyfinTokenEnc]);
  tables.users = tables.users.map(({ jellyfinTokenEnc, ...user }) => user);
  const text = `{"sealedWith":${JSON.stringify(SECRET)},"login":${JSON.stringify(LOGIN)},"logins":${JSON.stringify(logins)},"signs":${JSON.stringify(signs)},\n"files":${JSON.stringify(files)},\n"links":${JSON.stringify(links)},\n"copies":${JSON.stringify(copies)},\n"tables":${JSON.stringify(tables)},\n"changes":${JSON.stringify(changes)},\n"cases":[\n${out.join(",\n")}\n]}\n`;
  if (text.includes(KEY) || text.includes(JSON.stringify(TMP).slice(1, -1))) throw new Error("the key or the folder's place is in the recording");
  fs.writeFileSync(path.join(here, "local-files.json"), text);
  await db.close(); // so that the folder can go
  console.log(`local-files.json: ${out.length} requests, ${left} left to Node, ${text.length} bytes`, JSON.stringify(changes));
}

main().then(() => 0, (e) => { console.error(e); return 1; }).then((code) => {
  try { fs.rmSync(TMP, { recursive: true, force: true }); } catch { /* something is still open */ }
  process.exit(code);
});
