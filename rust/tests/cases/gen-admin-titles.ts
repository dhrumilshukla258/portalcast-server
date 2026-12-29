// Writes rust/tests/cases/admin-titles.json: what Admin's tools for titles and libraries answer and store in Node
// (src/routes/admin/titleImages.ts, titleMatch.ts, titleMerge.ts, src/routes/library/admin.ts over customArt.ts,
// metaEnrichment.ts and scanner.ts), and the channels' logos (src/content/channels.ts). Each scenario is a small
// database of invented titles and a list of requests; per request the answer, what TMDB was asked and which of the
// columns that matter here changed. rust/crates/admin/src/admin_titles.rs, custom_art.rs, admin_libraries.rs and
// channel_logos.rs take the same steps. Where they differ on purpose the step says so (`differs`).
// How a match is stored in full is recorded in enrich-fixups.json and library-scan.json.
// Nothing leaves this process; the database and the folders are made in a temporary folder.
// Run: node scripts/in-temp.mjs rust/tests/cases/gen-admin-titles.ts
import "./provider-stand-in"; // first: from here on no connection leaves this machine
import axios from "axios"; // the instance src/ uses
import crypto from "crypto";
import fs from "fs";
import http from "http";
import https from "https";
import os from "os";
import path from "path";

const shut = (what: string) => (..._args: any[]) => { throw new Error(`a generator tried to reach the network (${what})`); };
for (const m of [http, https] as any[]) for (const f of ["request", "get"]) m[f] = shut(f);
(globalThis as any).fetch = shut("fetch");
for (const m of ["get", "post", "put", "patch", "delete", "head", "options", "request"]) (axios as any)[m] = shut(`axios.${m}`);

const folder = fs.realpathSync(fs.mkdtempSync(path.join(os.tmpdir(), "pc-gen-admin-titles-")));
const SECRET = crypto.randomBytes(24).toString("hex"); // another one each run
process.env.JWT_SECRET = SECRET;
fs.mkdirSync(path.join(folder, "data"));
process.env.SQLITE_DB_PATH = path.join(folder, "data");
for (const name of ["TMDB_API_READ_TOKEN", "JELLYFIN_URL", "JELLYFIN_API_KEY", "MEDIA_ROOTS", "PUBLIC_BASE_URL"]) delete process.env[name];
const here = path.dirname(new URL(import.meta.url).pathname.replace(/^\/([A-Za-z]:)/, "$1"));
const media = path.join(folder, "media");
/** The folders under the media root; Rust's test makes the same. */
const FOLDERS = ["Films/Glass Orchard (2019)", "films b", "Äpfel", "Shows", ".hidden", "10", "9"];
for (const name of FOLDERS) fs.mkdirSync(path.join(media, name), { recursive: true });
fs.mkdirSync(path.join(folder, "outside"));
fs.writeFileSync(path.join(media, "a file"), "");
fs.symlinkSync(path.join(folder, "outside"), path.join(media, "way out"), "junction");

// ── time ────────────────────────────────────────────────────────────────────────────────────
const RealDate = Date;
const START = RealDate.UTC(2026, 11, 22, 10, 0, 0, 0);
let clock = START;
class StoodDate extends RealDate {
  constructor(...args: any[]) {
    if (args.length) super(...(args as [any]));
    else super(clock);
  }
  static now() { return clock; }
}
globalThis.Date = StoodDate as DateConstructor;
// A pause of the code recorded is over at once and moves the clock; every other timer is real.
const realTimeout = globalThis.setTimeout;
(globalThis as any).setTimeout = (run: any, ms = 0, ...args: any[]) => {
  const caller = String(new Error().stack).split("\n")[2] ?? "";
  if (/src[\\/]content[\\/](channels|metaEnrichment)/.test(caller)) { clock += ms; return setImmediate(run, ...args); }
  return realTimeout(run, ms, ...args);
};

// ── what is outside ─────────────────────────────────────────────────────────────────────────
type Row = Record<string, any>;
type Reply = { json?: any; status?: number; away?: boolean; text?: string };
type World = Record<string, Reply>;
const ok = (json: any): Reply => ({ json });
const AWAY: Reply = { away: true };
let world: World = {};
let begun = clock;
let asks: Row[] = [];
async function outside(url: string): Promise<any> {
  const tmdb = "https://api.themoviedb.org/3";
  const images = "https://image.tmdb.org";
  const isImage = url.startsWith(images);
  if (!isImage && !url.startsWith(tmdb)) throw new Error(`asked outside: ${url}`);
  const ask = isImage ? url.slice("https://".length) : url.slice(tmdb.length);
  const got = world[ask] ?? world["*"] ?? { status: 404 };
  asks.push({ at: clock - begun, ask, ...got });
  if (got.away) throw Object.assign(new Error("socket hang up"), { code: "ECONNRESET" });
  if (got.status) throw Object.assign(new Error(`Request failed with status code ${got.status}`), { response: { status: got.status } });
  return { data: got.text !== undefined ? Buffer.from(got.text, "latin1") : structuredClone(got.json) };
}

const EXTRA = "&include_image_language=null,en";
const filmPath = (id: number) => `/movie/${id}?append_to_response=credits,videos,keywords,images,external_ids,release_dates${EXTRA}`;
const searchPath = (kind: string, q: string, year?: string) => `/search/${kind}?query=${encodeURIComponent(q)}&language=en-US${year ? `&${kind === "movie" ? "year" : "first_air_date_year"}=${year}` : ""}`;
const film = (id: number, title: string, extra: Row = {}) => ok({
  id, title, original_title: title, release_date: "2019-03-04", original_language: "en", overview: `What happens in "${title}".`, poster_path: `/p${id}.jpg`, backdrop_path: `/b${id}.jpg`, genres: [], production_countries: [], vote_average: 7, vote_count: 8,
  credits: { cast: [], crew: [] }, videos: { results: [] }, keywords: { keywords: [] }, images: { backdrops: [], logos: [{ file_path: `/l${id}.png`, iso_639_1: "en", vote_average: 1 }] }, release_dates: { results: [] }, ...extra,
});

// ── scenarios ───────────────────────────────────────────────────────────────────────────────
interface Step { ask: [string, string]; body?: any; form?: { type: string; text: string }; world?: World; differs?: string }
interface Scenario { name: string; settings?: Row; tables: Record<string, Row[]>; steps: Step[] }
const AT = "2026-12-01 08:00:00.000 +00:00";
const title = (id: string, extra: Row = {}): Row => ({
  id, type: id.startsWith("series") ? "series" : "movie", name: id, year: "2019", source: "none", enrichedAt: AT, groupKey: `g:${id}`, trimmedName: id, portalCategoryId: "1", isRepresentative: 1, createdAt: AT, updatedAt: AT, ...extra,
});
const TMDB = "https://image.tmdb.org/t/p";
const lock = (v: Row) => JSON.stringify(v);

// Forms are text here: one letter for one byte.
const B = "----made0up";
const PNG = "\x89PNG\r\n\x1a\n an invented picture";
const WEBP = "RIFF....WEBP an invented picture";
const part = (head: string, content: string) => `--${B}\r\nContent-Disposition: form-data; ${head}\r\n\r\n${content}\r\n`;
const kindPart = (kind: string) => part('name="kind"', kind);
const filePart = (content: string, name = "a.png") => part(`name="file"; filename="${name}"\r\nContent-Type: image/png`, content);
const END = `--${B}--\r\n`;
const form = (text: string, type = `multipart/form-data; boundary=${B}`) => ({ type, text });
const image = (file: string, language: string | null, votes: number, extra: Row = {}) => ({ file_path: file, width: 1000, height: 1500, iso_639_1: language, vote_average: votes, ...extra });
const upload = (id: string, f: Step["form"], differs?: string): Step => ({ ask: ["POST", `/api/admin/titles/${id}/images/upload`], form: f, ...(differs ? { differs } : {}) });

const LIBRARY = (id: number, name: string, extra: Row = {}) => ({ id, name, kind: "movies", folders: JSON.stringify([`/gone/${id}`]), enabled: 1, createdAt: AT, updatedAt: AT, ...extra });
const ITEM = (id: number, libraryId: number, name: string, extra: Row = {}) => ({ id, libraryId, kind: "movie", root: `/gone/${libraryId}`, relPath: name, name, year: "2019", createdAt: AT, updatedAt: AT, ...extra });

const SCENARIOS: Scenario[] = [
  {
    name: "own pictures",
    tables: {
      content_meta: [
        title("movie_1", { groupKey: "g", tmdbId: 500, poster: `${TMDB}/w500/p500.jpg`, backdrop: "http://pictures.invalid/b.jpg", logo: null }),
        title("movie_2", { groupKey: "g", poster: "http://pictures.invalid/p.jpg", artLocked: lock({ logo: "logo.png", v: 1700000000 }), logo: "local-art:cmovie_2:logo:1700000000" }),
        title("series_L4", { portalCategoryId: "local", groupKey: null, poster: "local-art:4:poster:12" }),
        title("movie_9", { groupKey: "other", poster: "p9" }),
      ],
    },
    steps: [
      { ask: ["GET", "/api/admin/titles/movie_1/images"], world: { "/movie/500/images?include_image_language=en,null,hi": ok({
        posters: [image("/hi.jpg", "hi", 9), image("/en1.jpg", "en", 5), image("/none.jpg", null, 5.5), image("/en2.jpg", "en", 5), { iso_639_1: "en" }, image("/bare.jpg", "en", 0, { width: undefined, vote_average: undefined })],
        backdrops: Array.from({ length: 45 }, (_, i) => image(`/b${i}.jpg`, null, i)), logos: [image("/l.svg", "en", 1), image("/l.png", "en", 1)],
      }) } },
      { ask: ["GET", "/api/admin/titles/movie_1/images"], world: { "*": AWAY } },
      { ask: ["GET", "/api/admin/titles/movie_2/images"] }, { ask: ["GET", "/api/admin/titles/series_L4/images"] }, { ask: ["GET", "/api/admin/titles/movie_3/images"] }, { ask: ["GET", "/api/admin/titles/other_3/images"] },
      upload("movie_1", form(kindPart("poster") + filePart(PNG) + END)),
      upload("movie_2", form("before\r\n" + filePart(WEBP, "../../x.svg") + kindPart("backdrop") + END)),
      upload("series_L4", form(kindPart("logo") + filePart("\xff\xd8\xff\xe0 an invented picture") + END)),
      upload("movie_1", form(kindPart("poster") + END)), upload("movie_1", form(filePart(PNG) + END)), upload("movie_1", form(kindPart("banner") + filePart(PNG) + END)),
      upload("movie_1", form(kindPart("poster") + filePart("<svg xmlns='http://www.w3.org/2000/svg'><script/></svg>") + END), "the words name only what is taken"),
      upload("movie_1", form(kindPart("poster") + filePart("") + END), "the words name only what is taken"),
      upload("movie_9", form(kindPart("poster") + filePart("GIF89a and more than that") + END), "a GIF is never shown, so it is not taken"),
      upload("movie_1", form(kindPart("poster") + filePart(PNG).slice(0, -9)), "in its words"),
      upload("movie_1", form(kindPart("poster") + filePart(PNG) + filePart(PNG) + END), "in its words"),
      upload("movie_1", form(kindPart("poster") + filePart(PNG) + END, "application/octet-stream"), "in its words"),
      upload("movie_1", form(kindPart("poster") + filePart(PNG) + END, "multipart/form-data"), "in its words"),
      upload("movie_3", form(kindPart("poster") + filePart(PNG) + END), "404 for a title that is not there"),
      upload("movie_.", form(kindPart("poster") + filePart(PNG) + END)),
      { ask: ["POST", "/api/admin/titles/movie_9/images"], body: { kind: "poster", tmdbPath: "/new.jpg" }, world: { "image.tmdb.org/t/p/w780/new.jpg": { text: WEBP } } },
      { ask: ["POST", "/api/admin/titles/movie_9/images"], body: { kind: "backdrop", tmdbPath: "/n-e_w.png" }, world: { "image.tmdb.org/t/p/original/n-e_w.png": { text: WEBP } } },
      { ask: ["POST", "/api/admin/titles/movie_9/images"], body: { kind: "logo", tmdbPath: "/gone.png" }, differs: "in its words" },
      ...["/../x.jpg", "/a/b.jpg", "a.jpg", "/a.svg", "/a.jpg?x=1", "//other.invalid/a.jpg", "/a.jpg\n"].map((tmdbPath): Step => ({ ask: ["POST", "/api/admin/titles/movie_9/images"], body: { kind: "poster", tmdbPath } })),
      { ask: ["POST", "/api/admin/titles/movie_9/images"], body: { kind: "poster" } }, { ask: ["POST", "/api/admin/titles/movie_9/images"], body: { kind: "x", tmdbPath: "/a.jpg" } }, { ask: ["POST", "/api/admin/titles/movie_9/images"] },
      { ask: ["GET", "/api/admin/titles/movie_2/images"] },
      { ask: ["DELETE", "/api/admin/titles/movie_1/images/banner"] }, { ask: ["DELETE", "/api/admin/titles/movie_1/images/logo"], world: { [filmPath(500)]: film(500, "Glass Orchard") } },
      { ask: ["DELETE", "/api/admin/titles/movie_1/images/poster"], world: { [filmPath(500)]: AWAY }, differs: "without TMDB's answer the picture stays" },
    ],
  },
  {
    name: "back to the automatic picture",
    tables: {
      content_meta: [
        title("movie_1", { groupKey: "g", tmdbId: 500, poster: "local-art:cmovie_1:poster:5", backdrop: "local-art:cmovie_1:backdrop:5", backdropHd: "local-art:cmovie_1:backdrop:5", artLocked: lock({ poster: "poster.png", backdrop: "backdrop.jpg", v: 5 }) }),
        title("movie_2", { groupKey: "g", poster: "local-art:cmovie_1:poster:5", artLocked: lock({ poster: "@movie_1", v: 5 }) }),
        title("movie_3", { groupKey: "elsewhere", tmdbId: 404, poster: "local-art:cmovie_1:poster:5", artLocked: lock({ poster: "@movie_1", v: 5 }) }),
        title("movie_4", { groupKey: "no", poster: "p4" }),
      ],
    },
    steps: [
      { ask: ["DELETE", "/api/admin/titles/movie_1/images/poster"], world: { [filmPath(500)]: film(500, "Glass Orchard") } },
      { ask: ["DELETE", "/api/admin/titles/movie_2/images/backdrop"] },
      { ask: ["DELETE", "/api/admin/titles/movie_1/images/backdrop"], world: { [filmPath(500)]: film(500, "Glass Orchard") } },
      { ask: ["DELETE", "/api/admin/titles/movie_4/images/poster"] },
    ],
  },
  {
    name: "matches",
    tables: {
      content_meta: [
        title("movie_1", { name: "The Moon", groupKey: "movie:the moon:2019", tmdbId: 5, imdbId: "tt0000005", tmdbIdLocked: 5 }), title("movie_2", { name: "The Moon 4K", groupKey: "movie:the moon:2019", year: null }),
        title("movie_L3", { name: "The Moon", portalCategoryId: "local" }), title("series_5", { name: "Lantern Bay", year: "" }),
      ],
      libraries: [LIBRARY(1, "Films")], local_items: [ITEM(3, 1, "The Moon")],
    },
    steps: [
      ...["movie_1", "movie_2", "series_5", "movie_L3", "movie_99", "movie_1%2F..", "x"].map((id): Step => ({ ask: ["GET", `/api/admin/titles/${id}/match`] })),
      ...[0, -1, 1.5, "abc", "1e400", {}, "0x"].map((tmdbId): Step => ({ ask: ["POST", "/api/admin/titles/movie_1/match"], body: { tmdbId } })),
      { ask: ["POST", "/api/admin/titles/movie_1/match"], body: { tmdbId: 1001 }, world: { [filmPath(1001)]: film(1001, "The Moon") } },
      { ask: ["POST", "/api/admin/titles/movie_1/match"], body: { tmdbId: " 1001 " }, world: { [filmPath(1001)]: film(1001, "The Moon") } },
      { ask: ["POST", "/api/admin/titles/movie_1/match"], body: { tmdbId: 404 } },
      { ask: ["POST", "/api/admin/titles/movie_1/match"], body: { tmdbId: 1002 }, world: { "*": AWAY }, differs: "it says that TMDB is away" },
      { ask: ["POST", "/api/admin/titles/movie_L3/match"], body: { tmdbId: 1001 } }, { ask: ["POST", "/api/admin/titles/x/match"], body: { tmdbId: 1001 } },
      { ask: ["POST", "/api/admin/titles/movie_1/match"], body: { tmdbId: null }, world: { "*": ok({ results: [] }) } },
      { ask: ["POST", "/api/admin/libraries/items/3/match"], body: { tmdbId: 1001 }, world: { [filmPath(1001)]: film(1001, "The Moon") } },
      { ask: ["POST", "/api/admin/libraries/items/3/match"], body: { tmdbId: "x" } }, { ask: ["POST", "/api/admin/libraries/items/99/match"], body: { tmdbId: 1001 } },
      { ask: ["POST", "/api/admin/libraries/items/3/match"], body: { tmdbId: "" }, world: { "*": ok({ results: [] }) } },
    ],
  },
  {
    name: "merges",
    tables: {
      content_meta: [
        title("movie_1", { name: "Glass Orchard - HD", trimmedName: "Glass Orchard", tmdbId: 7, groupKey: "movie:glass orchard:tmdb7", poster: `${TMDB}/w500/p7.jpg` }), title("movie_2", { name: "Glass Orchard UHD", tmdbId: 7, groupKey: "movie:glass orchard:tmdb7", isRepresentative: 0 }),
        title("movie_L3", { name: "Glass Orchard: Part One", trimmedName: "Glass Orchard: Part One", tmdbId: 7, groupKey: "movie:glass orchard part one:tmdb7", portalCategoryId: "local", poster: null }),
        title("series_4", { name: "Glass Orchard Nights", tmdbId: 8, groupKey: "series:glass orchard nights:tmdb8", trimmedName: null, year: null }),
      ],
    },
    steps: [
      { ask: ["GET", "/api/admin/titles/merge-search?type=movie&q=glass%20orch"] }, { ask: ["GET", "/api/admin/titles/merge-search?type=series&q=NIGHTS"] }, { ask: ["GET", "/api/admin/titles/merge-search?type=movie&q=g"] }, { ask: ["GET", "/api/admin/titles/merge-search?type=movie&q=l%25s"] }, { ask: ["GET", "/api/admin/titles/merge-search?type=x&q=glass"] },
      { ask: ["GET", "/api/admin/titles/movie_L3/merges"] }, { ask: ["GET", "/api/admin/titles/movie_99/merges"] }, { ask: ["GET", "/api/admin/titles/x/merges"] },
      { ask: ["POST", "/api/admin/titles/movie_L3/merge"], body: { into: "series_4" } }, { ask: ["POST", "/api/admin/titles/movie_L3/merge"], body: { into: "movie_L3" } }, { ask: ["POST", "/api/admin/titles/movie_L3/merge"], body: { into: "movie_99" } }, { ask: ["POST", "/api/admin/titles/movie_L3/merge"], body: {} },
      { ask: ["POST", "/api/admin/titles/movie_L3/merge"], body: { into: "movie_1" } }, { ask: ["POST", "/api/admin/titles/movie_L3/merge"], body: { into: "movie_1" } },
      { ask: ["GET", "/api/admin/titles/movie_L3/merges"] }, { ask: ["GET", "/api/admin/titles/movie_1/merges"] },
      { ask: ["DELETE", "/api/admin/title-merges?from=other"] }, { ask: ["DELETE", "/api/admin/title-merges?from=movie:nobody:"] }, { ask: ["DELETE", "/api/admin/title-merges?from=movie%3Aglass+orchard%20part%20one%3Atmdb7"] },
      { ask: ["GET", "/api/admin/titles/movie_1/merges"] },
    ],
  },
  {
    name: "titles to choose from",
    tables: { content_meta: [] },
    steps: [
      ...["", "%20"].map((q): Step => ({ ask: ["GET", `/api/admin/libraries/match-search?q=${q}`] })),
      { ask: ["GET", "/api/admin/libraries/match-search?q=Glass%20%26%20Orchard&year=2019"], world: {
        [searchPath("movie", "Glass & Orchard", "2019")]: ok({ results: [{ id: 1, title: "One", release_date: "2019-01-01", poster_path: "/1.jpg", overview: "O" }, { id: 2, name: "Two" }, { title: "none" }] }),
        [searchPath("movie", "Glass & Orchard")]: ok({ results: [{ id: 2, title: "Two" }, ...Array.from({ length: 15 }, (_, i) => ({ id: i + 3, title: `T${i}`, release_date: "" }))] }),
      } },
      { ask: ["GET", "/api/admin/libraries/match-search?q=Lantern&kind=series"], world: { [searchPath("tv", "Lantern")]: ok({ results: [{ id: 5, name: "Lantern Bay", first_air_date: "2015-09-01" }] }) } },
      { ask: ["GET", "/api/admin/libraries/match-search?q=1917"], world: { "/movie/1917": ok({ id: 1917, title: "By its id" }), [searchPath("movie", "1917")]: ok({ results: [{ id: 530, title: "By its name" }, { id: 1917, title: "Again" }] }) } },
      { ask: ["GET", `/api/admin/libraries/match-search?q=${encodeURIComponent("https://www.imdb.com/title/TT3741834/?ref_=x")}`], world: { "/find/tt3741834?external_source=imdb_id": ok({ movie_results: [{ id: 8 }], tv_results: [] }), "/movie/8": ok({ id: 8, title: "Found" }) } },
      { ask: ["GET", `/api/admin/libraries/match-search?q=${encodeURIComponent("https://www.themoviedb.org/movie/9-nine")}`], world: { "/movie/9": ok({ id: 9, title: "Nine" }) } },
      { ask: ["GET", "/api/admin/libraries/match-search?q=themoviedb.org/movie/404"] },
      { ask: ["GET", "/api/admin/libraries/match-search?q=Nobody"], world: { [searchPath("movie", "Nobody")]: ok({ results: [] }) } },
      { ask: ["GET", "/api/admin/libraries/match-search?q=Away"], world: { "*": AWAY }, differs: "it says that TMDB is away" },
    ],
  },
  {
    name: "libraries",
    settings: { mediaRoots: ["<media>"] },
    tables: {
      libraries: [LIBRARY(1, "Old", { lastScanAt: AT, lastScanSummary: "Old: 2 titles" }), LIBRARY(2, "Theirs", { source: "jellyfin", kind: "series", folders: JSON.stringify(["0".repeat(32)]) }), LIBRARY(3, "Bare", { folders: null, enabled: 0 })],
      local_items: [
        ITEM(1, 1, "Copper Moon", { matchedTmdbId: 9, tmdbIdLocked: 9 }), ITEM(2, 1, "Amber Tide"), ITEM(3, 1, "Willow Gate", { missingSince: AT, matchedTmdbId: 4 }), ITEM(4, 1, "ÄRGER", { missingSince: AT }),
        ITEM(5, 2, "Lantern Bay", { kind: "series", root: "jellyfin", relPath: "0".repeat(32) }),
      ],
      media_files: [{ id: 1, itemId: 1, libraryId: 1, root: "/gone/1", relPath: "a.mkv", createdAt: AT, updatedAt: AT }, { id: 2, itemId: 3, libraryId: 1, root: "/gone/1", relPath: "b.mkv", missingSince: AT, createdAt: AT, updatedAt: AT }],
      content_meta: [title("movie_L1", { portalCategoryId: "local", poster: `${TMDB}/w500/p9.jpg`, trimmedName: "Copper Moon" }), title("series_L5", { portalCategoryId: "local", poster: "local-art:5:poster:7" })],
    },
    steps: [
      { ask: ["GET", "/api/admin/libraries"] },
      ...["1", "2", "99"].map((id): Step => ({ ask: ["GET", `/api/admin/libraries/${id}/items`] })), { ask: ["GET", "/api/admin/libraries/x/items"], differs: "no error for an id that is no number" },
      ...["filter=unmatched", "filter=missing", "filter=all&q=MOON", "q=%C3%A4rger", "q=nothing"].map((q): Step => ({ ask: ["GET", `/api/admin/libraries/1/items?${q}`] })),
      ...["", "?path=", "?path=<media>", "?path=<media>/Films", "?path=<media>/Films/..", "?path=<media>/..", "?path=<media>/../outside", "?path=<media>/way out", "?path=<media>/a file", "?path=<media>/none", "?path=/"].map((q): Step => ({ ask: ["GET", `/api/admin/libraries/browse${q}`] })),
      ...[{}, { name: " " }, { name: "New" }, { name: "New", folders: [] }, { name: "New", folders: ["<media>/../outside"] }, { name: "New", folders: ["<media>/Films", "<media>/way out"] }, { name: "New", folders: "x" }].map((body): Step => ({ ask: ["POST", "/api/admin/libraries"], body })),
      { ask: ["POST", "/api/admin/libraries"], body: { name: `  ${"n".repeat(90)}`, folders: ["<media>/films b", " <media>/Shows/../films b ", "", null, "<media>/Shows"], kind: "series" } },
      { ask: ["POST", "/api/admin/libraries"], body: { name: 7, folders: ["<media>/Shows"], kind: "x" } },
      { ask: ["PUT", "/api/admin/libraries/1"], body: { name: " Renamed ", enabled: 0 } }, { ask: ["PUT", "/api/admin/libraries/1"], body: {} }, { ask: ["PUT", "/api/admin/libraries/1"], body: { folders: ["<media>/Films"], enabled: true } },
      { ask: ["PUT", "/api/admin/libraries/1"], body: { name: "" } }, { ask: ["PUT", "/api/admin/libraries/1"], body: { folders: ["/"] } }, { ask: ["PUT", "/api/admin/libraries/2"], body: { folders: ["<media>/Films"] } }, { ask: ["PUT", "/api/admin/libraries/2"], body: { enabled: false } }, { ask: ["PUT", "/api/admin/libraries/99"], body: { name: "x" } }, { ask: ["PUT", "/api/admin/libraries/x"], body: {}, differs: "no error for an id that is no number" },
      { ask: ["GET", "/api/admin/jellyfin/test"] },
      { ask: ["DELETE", "/api/admin/libraries/99"] }, { ask: ["DELETE", "/api/admin/libraries/1"] }, { ask: ["DELETE", "/api/admin/libraries/2"] }, { ask: ["GET", "/api/admin/libraries"] },
    ],
  },
  {
    name: "Jellyfin's library stays",
    settings: { jellyfinUrl: "http://jellyfin.invalid:8096", jellyfinApiKey: "<made up>" },
    tables: {
      libraries: [LIBRARY(1, "Films", { source: "jellyfin", folders: JSON.stringify(["1".repeat(32)]) })], local_items: [ITEM(1, 1, "Copper Moon", { root: "jellyfin", relPath: "2".repeat(32) })],
      content_meta: [title("movie_L1", { portalCategoryId: "local" })],
    },
    steps: [{ ask: ["DELETE", "/api/admin/libraries/1"] }],
  },
];

/** The columns that matter here. */
const TABLES: Record<string, string[]> = {
  content_meta: ["id", "artLocked", "poster", "backdrop", "backdropHd", "logo", "tmdbId", "tmdbIdLocked", "groupKey"],
  libraries: ["id", "name", "kind", "source", "folders", "enabled"], local_items: ["id", "tmdbIdLocked", "matchedTmdbId"], media_files: ["id"], system_config: ["key", "value"],
};

async function main() {
  (axios as any).get = outside;
  const { initDB, databasePath } = await import("../../../src/db");
  await initDB();
  const { loadSettings, saveSetting, resetSetting } = await import("../../../src/config/settings");
  await loadSettings();
  const { createJWT } = await import("../../../src/auth/jwt");
  const { loadTitleMerges } = await import("../../../src/content/titleMerges");
  const { clearXtreamMem, xtreamCache } = await import("../../../src/services/xtreamCache");
  const { isScanning } = await import("../../../src/content/library/scanner");
  const { viewersReady } = await import("../../../src/content/viewers");
  await viewersReady();
  const Hapi = await import("@hapi/hapi");
  const server = Hapi.server();
  for (const [file, name] of [["admin/titleImages", "titleImageRoutes"], ["admin/titleMatch", "titleMatchRoutes"], ["admin/titleMerge", "titleMergeRoutes"], ["library/admin", "libraryAdminRoutes"]]) {
    server.route((await import(`../../../src/routes/${file}`))[name]);
  }
  const authorization = `Bearer ${createJWT({ role: "admin" }, 24 * 3600)}`;

  const sqlite3 = ((await import("sqlite3")) as any).default;
  const raw = await new Promise<any>((yes, no) => { const db = new sqlite3.Database(databasePath, (e: any) => (e ? no(e) : yes(db))); });
  raw.configure("busyTimeout", 5000);
  const q = (sql: string, args: any[] = []) => new Promise<Row[]>((yes, no) => raw.all(sql, args, (e: any, rows: Row[]) => (e ? no(e) : yes(rows))));
  await q("PRAGMA foreign_keys=OFF");
  const insert = (table: string, row: Row) => q(`INSERT INTO \`${table}\` (${Object.keys(row).map((c) => `\`${c}\``).join(", ")}) VALUES (${Object.keys(row).map(() => "?").join(", ")})`, Object.values(row));

  // Paths are written as "<media>/Films", on every system.
  const hide = (text: string) => {
    const inJson = JSON.stringify(media).slice(1, -1);
    const cut = text.replaceAll(inJson, "<media>").replaceAll(media, "<media>");
    return cut.replace(/<media>[^"]*/g, (m) => m.replaceAll("\\\\", "/"));
  };
  const show = <T,>(value: T): T => (value === undefined ? value : JSON.parse(JSON.stringify(value).replaceAll("<media>", JSON.stringify(media).slice(1, -1)).replaceAll("<made up>", SECRET)));
  const dump = async () => {
    const out: Record<string, Row[]> = {};
    for (const [t, columns] of Object.entries(TABLES)) {
      const rows = await q(`SELECT ${columns.map((c) => `\`${c}\``).join(", ")} FROM \`${t}\` ORDER BY ${columns[0]}`);
      const mine = rows.filter((r) => t !== "system_config" || r.key === "title_merges");
      out[t] = mine.map((r) => Object.fromEntries(Object.entries(r).map(([k, v]) => [k, typeof v === "string" ? hide(v) : v])));
    }
    return out;
  };

  const scenarios: any[] = [];
  for (const s of SCENARIOS) {
    for (const t of [...Object.keys(TABLES), "content_genres", "content_countries", "content_themes", "people", "title_people", "xtream_cache", "sqlite_sequence"]) await q(`DELETE FROM \`${t}\``);
    fs.rmSync(path.join(folder, "data", "custom-art"), { recursive: true, force: true });
    clearXtreamMem();
    clock = START;
    await loadSettings();
    const settings: Row = { tmdbToken: "made-up", ...s.settings };
    for (const key of ["mediaRoots", "jellyfinUrl", "jellyfinApiKey"]) if (!(key in settings)) await resetSetting(key);
    for (const [k, v] of Object.entries(settings)) await saveSetting(k, show(v));
    for (const [t, rows] of Object.entries(s.tables)) for (const r of rows) await insert(t, r);
    await loadTitleMerges();
    let known = await dump();
    const steps: any[] = [];
    for (const step of s.steps) {
      clock += 61_007;
      begun = clock;
      asks = [];
      world = step.world ?? {};
      const [method, url] = step.ask;
      const headers: Row = { host: "play.example.org", authorization };
      let payload: any;
      if (step.form) { headers["content-type"] = step.form.type; payload = Buffer.from(step.form.text, "latin1"); }
      else if (step.body !== undefined) { headers["content-type"] = "application/json"; payload = JSON.stringify(show(step.body)); }
      const [where, query] = url.split("?");
      const sent = query === undefined ? where : `${where}?${query.replace(/<media>.*$/, (p) => encodeURIComponent(p.replace("<media>", media)))}`;
      const res = await server.inject({ method, url: sent, headers, payload } as any);
      while (isScanning()) await new Promise((r) => realTimeout(r, 5));
      const now = await dump();
      const after = Object.fromEntries(Object.entries(now).filter(([t, rows]) => JSON.stringify(rows) !== JSON.stringify(known[t])));
      known = now;
      const { world: _, ...told } = step;
      steps.push({ ...told, now: begun, asks, status: res.statusCode, text: hide(res.payload).replace(/([&?]s=)[\w-]+/g, "$1<signed>"), after });
    }
    const tables = Object.fromEntries(Object.entries(s.tables).map(([t, rows]) => [t, rows]));
    scenarios.push({ name: s.name, settings: s.settings ?? {}, tables, steps });
  }

  // ── channels ───────────────────────────────────────────────────────────────────────────────
  const { resolveTmdbChannelLogos, refreshChannelLogos, channelStampState } = await import("../../../src/content/channels");
  const { initialConfig } = await import("../../../src/config/server");
  (initialConfig as any).contextPath = "portal";
  await q("DELETE FROM content_meta");
  await q("DELETE FROM xtream_cache");
  clearXtreamMem();
  clock = START;
  begun = clock;
  asks = [];
  const channel = (id: string, name: string, logo: string | null) => ({ id, name, logo, createdAt: AT, updatedAt: AT });
  const tables = {
    channels: [
      channel("1", "ZEE TELUGU SD", "sd.png"), channel("2", "ZEE TELUGU HD", "/logos/hd.png"), channel("3", "Zee Telugu 4K (hevc)", "4k.png"), channel("4", "STAR PLUS UK HD", "http://pictures.invalid/uk.png"), channel("5", "STAR PLUS INDIA", "in.png"), channel("6", "STAR PLUS", "later.png"),
      channel("7", "HUM TV", null), channel("8", "ZEE TV +1 USA", "a/b.png"), channel("9", "***", "none.png"), channel("10", "Colors & Tamil", "no.png"), channel("11", "ETV", ""), channel("12", "Sun TV", "sun.png"),
    ],
    content_meta: [
      ...["Zee5 : One", "Zee5 : Two", "Zee5 : Three", "Zee5 : Four", "Hum TV : A Show", "Star Maa | Another", "Sun TV - Third", "Asianet : Fourth"].map((name, i) => title(`series_${i + 1}`, { name, tmdbId: 100 + i })),
      title("series_20", { name: "Zee5 : One Again", tmdbId: 100 }), title("series_21", { name: "Aha : Unmatched" }), title("movie_22", { name: "Aha : A Film", tmdbId: 200 }), title("series_23", { name: "No Channel: At All", tmdbId: 201 }),
    ],
  };
  for (const [t, rows] of Object.entries(tables)) for (const r of rows) await insert(t, r);
  const kept = { "Sun TV": { logo: `${TMDB}/w185/kept.png`, at: START - 90 * 24 * 3600_000 }, "Asianet": { logo: null, at: START - 24 * 3600_000 }, "Voot": { logo: null, at: START - 8 * 24 * 3600_000 }, "Gone Channel": { logo: null, at: 5 } };
  await xtreamCache.set("channel_logos_tmdb", kept);
  const networks = (...list: [string, string | null][]) => ok({ networks: list.map(([name, logo_path]) => ({ name, logo_path })) });
  world = {
    "/tv/100?language=en-US": networks(["Other", "/o.png"], ["ZEE5", null]), "/tv/101?language=en-US": ok({}), "/tv/102?language=en-US": networks(["Zee5 Global", "/zee.SVG"]),
    "/tv/104?language=en-US": networks(["HUM", "/hum.png"]), "/tv/105?language=en-US": networks(["Star Maa HD", "/maa.svg"]),
  };
  // "/tv/101" gives no list: Node goes on to the next show.
  await resolveTmdbChannelLogos();
  refreshChannelLogos();
  for (let i = 0; i < 100 && !channelStampState().liveChannels.length; i++) await new Promise((r) => realTimeout(r, 20));
  const channels = { now: START, context: "portal", tables, kept, asks, stamp: channelStampState(), stored: await xtreamCache.get("channel_logos_tmdb") };
  if (!channels.stamp.liveChannels.length || !asks.length) throw new Error("no channel was read");

  const file = path.join(here, "admin-titles.json");
  fs.writeFileSync(file, JSON.stringify({ folders: FOLDERS, scenarios, channels }) + "\n");
  for (const s of scenarios) for (const x of s.steps) console.log(`${s.name}: ${x.ask.join(" ").slice(0, 90)} ${JSON.stringify(x.body ?? "").slice(0, 60)} -> ${x.status} ${x.text.slice(0, 150)} | asked ${x.asks.length}, changed ${Object.keys(x.after).join(" ") || "nothing"}`);
  console.log(JSON.stringify(channels.stamp), asks.map((a) => a.ask).join(" "));
  console.log(`admin-titles.json: ${scenarios.reduce((n, s) => n + s.steps.length, 0)} requests, ${fs.statSync(file).size} bytes`);
  const written = fs.readFileSync(file, "utf8");
  for (const own of [SECRET, path.basename(folder), path.basename(os.homedir())]) {
    if (written.includes(own)) { fs.rmSync(file); throw new Error("something of this machine is in the recording"); }
  }
}

main().then(() => process.exit(0), (e) => { console.error(e); process.exit(1); });
