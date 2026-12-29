// Writes rust/tests/cases/library-scan.json: what Node's scan of My Library's folders probes, asks of TMDB and
// leaves in the database (content/library/scanner.ts, naming.ts, nfo.ts, probe.ts, art.ts findArt). Each scenario
// is a small tree of invented files and a list of steps with changes between them; per step the questions, the
// files that were probed, the line it said and the tables that changed. Then the pure parts: names, NFO texts and
// ffprobe's answers, with what Node reads in them. rust/crates/library/src/library_scan.rs, library_names.rs, library_nfo.rs and
// library_probe.rs take the same.
// Paths are written with "/" and folders are listed by their names' bytes, as on Linux. Nothing leaves this
// process, ffprobe is never started, and time passes only in the pauses of src/content.
// Run: node scripts/in-temp.mjs rust/tests/cases/gen-library-scan.ts
import "./provider-stand-in"; // first: from here on no connection leaves this machine
import axios from "axios"; // the instance src/ uses (an `import()` gives another one)
import childProcess from "child_process";
import fs from "fs";
import os from "os";
import path from "path";
import { promisify } from "util";

const folder = fs.mkdtempSync(path.join(os.tmpdir(), "pc-gen-library-scan-"));
process.env.TZ = "UTC";
process.env.JWT_SECRET = "test-secret-for-the-library-scan-cases-only-9876543210";
process.env.SQLITE_DB_PATH = folder;
for (const name of ["TMDB_API_READ_TOKEN", "OMDB_API_KEY", "JELLYFIN_URL", "JELLYFIN_API_KEY"]) delete process.env[name];
const here = path.dirname(new URL(import.meta.url).pathname.replace(/^\/([A-Za-z]:)/, "$1"));
const disk = `${folder.replace(/\\/g, "/")}/disk`;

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
const realTimeout = globalThis.setTimeout;
(globalThis as any).setTimeout = (run: any, ms = 0, ...args: any[]) => {
  const caller = String(new Error().stack).split("\n")[2] ?? "";
  if (/src[\\/]content[\\/]/.test(caller)) { clock += ms; return setImmediate(run, ...args); }
  return realTimeout(run, ms, ...args);
};

// ── what is outside ─────────────────────────────────────────────────────────────────────────
type Row = Record<string, any>;
type Reply = { json?: any; status?: number; away?: boolean };
type World = Record<string, Reply>;
const ok = (json: any): Reply => ({ json });
const AWAY: Reply = { away: true };
let world: World = {};
let begun = clock;
let asks: Row[] = [];
let probes: string[] = [];

(axios as any).get = async (url: string) => {
  const tmdb = "https://api.themoviedb.org/3";
  if (!url.startsWith(tmdb)) throw new Error(`asked outside: ${url}`);
  const ask = url.slice(tmdb.length);
  let got: Reply = world[ask] ?? world["*"];
  if (!got) got = ask.startsWith("/search/") ? ok({ page: 1, results: [] }) : ask.startsWith("/find/") ? ok({ movie_results: [], tv_results: [] }) : ask === "/configuration" ? ok({ images: {} }) : { status: 404 };
  asks.push({ at: clock - begun, ask, ...got });
  if (got.away) throw Object.assign(new Error("socket hang up"), { code: "ECONNRESET" });
  if (got.status) throw Object.assign(new Error(`status ${got.status}`), { response: { status: got.status } });
  return { data: structuredClone(got.json) };
};

/** ffprobe: a file's first line is what it says of it, or {"exit": 1}. */
let says: string | null = null;
const program: any = () => { throw new Error("a program was to be started"); };
program[promisify.custom] = async (name: string, args: string[]) => {
  if (name !== "ffprobe") throw new Error("a program was to be started");
  if (says !== null) return { stdout: says, stderr: "" };
  const file = args.at(-1)!;
  probes.push(file.slice(disk.length + 1));
  const said = JSON.parse(fs.readFileSync(file, "utf8").split("\n")[0]);
  if (said.exit) throw new Error(`Command failed: ffprobe ${args.join(" ")}\n${file}: Invalid data found when processing input\n`);
  return { stdout: JSON.stringify(said.probe), stderr: "" };
};
for (const name of ["execFile", "spawn", "exec"]) (childProcess as any)[name] = program;

const EXTRA = "&include_image_language=null,en";
const filmPath = (id: number) => `/movie/${id}?append_to_response=credits,videos,keywords,images,external_ids,release_dates${EXTRA}`;
const showPath = (id: number) => `/tv/${id}?append_to_response=credits,videos,keywords,images,external_ids,content_ratings,aggregate_credits${EXTRA}`;
const searchPath = (kind: "movie" | "tv", q: string, year?: string) => `/search/${kind}?query=${encodeURIComponent(q)}&language=en-US${year ? `&${kind === "movie" ? "year" : "first_air_date_year"}=${year}` : ""}`;
const findPath = (id: string) => `/find/${id}?external_source=imdb_id`;
const film = (id: number, title: string, extra: Row = {}) => ok({
  id, title, original_title: title, release_date: "2019-03-04", original_language: "en", overview: `What happens in "${title}".`, poster_path: `/p${id}.jpg`, backdrop_path: `/b${id}.jpg`,
  genres: [{ id: 18, name: "Drama" }], production_countries: [{ iso_3166_1: "CA", name: "Canada" }], vote_average: 7.36, vote_count: 812, imdb_id: `tt${String(id).padStart(7, "0")}`,
  credits: { cast: [{ id: 11, name: "Ann Actor", character: "Lead", order: 0, gender: 1, profile_path: "/ann.jpg" }], crew: [{ id: 13, name: "Dee Rector", job: "Director", gender: 0 }] },
  videos: { results: [] }, keywords: { keywords: [] }, images: { backdrops: [], logos: [{ file_path: `/l${id}.png`, iso_639_1: "en", vote_average: 1 }] },
  release_dates: { results: [] }, runtime: 101, tagline: "Look again", production_companies: [{ name: "Studio One" }], ...extra,
});
const show = (id: number, name: string, extra: Row = {}) => ok({
  id, name, original_name: name, first_air_date: "2015-09-01", original_language: "en", overview: `About ${name}.`, poster_path: `/p${id}.jpg`, backdrop_path: null, genres: [], origin_country: ["IN"],
  vote_average: 8, vote_count: 9, external_ids: { imdb_id: null }, created_by: [], credits: { cast: [], crew: [] }, aggregate_credits: { cast: [] }, videos: { results: [] }, keywords: { results: [] },
  images: { backdrops: [], logos: [] }, content_ratings: { results: [] }, episode_run_time: [42], networks: [], ...extra,
});
const hits = (...list: Row[]) => ok({ page: 1, results: list });
const hit = (id: number, title: string, release_date: string) => ({ id, title, original_title: title, release_date, popularity: 5 });
const showHit = (id: number, name: string) => ({ id, name, original_name: name, first_air_date: "2015-09-01", popularity: 5 });

// ── the files ───────────────────────────────────────────────────────────────────────────────
/** `text`: what is in it. `at`: its time in seconds. `gone`: it, or its folder, is taken away. */
interface File { path: string; text?: string; at?: number; gone?: boolean }
const AT = 1_790_000_000;
const video = (width: number, height: number, extra: Row = {}, more: Row[] = []) => JSON.stringify({ probe: {
  streams: [{ index: 0, codec_type: "video", codec_name: "hevc", width, height, ...extra }, { index: 1, codec_type: "audio", codec_name: "eac3", channels: 6, tags: { language: "eng", title: "Main" }, disposition: { default: 1, forced: 0 } }, ...more],
  format: { format_name: "matroska,webm", duration: "5400.250000" },
} });
const plain = (p: string, text = video(1920, 1080), at = AT): File => ({ path: p, text: `${text}\n${"-".repeat(p.length)}`, at });
const note = (p: string, text = "x", at = AT): File => ({ path: p, text, at });
const BROKEN = JSON.stringify({ exit: 1 });

const COPPER = `<?xml version="1.0" encoding="UTF-8"?>\n<movie>\n  <title>Copper Moon &amp; Sun</title><originaltitle>Kupfermond</originaltitle>
  <plot><![CDATA[A moon <made> of copper.]]></plot><year>2001</year><mpaa>Rated PG-13</mpaa><runtime>97</runtime><rating>7.25</rating><genre>Drama / Mystery</genre><genre>Drama</genre><country>Canada</country>
  <studio>Moon Works</studio><director>Dee Rector</director><credits>Wes Writer</credits><set><name>Metal Moons</name><overview>x</overview></set>
  <actor><name>Ann Actor</name><role>The Smith</role><order>1</order></actor><actor><name>Ben Player</name><order>0</order></actor><actor><name>Pro Ducer</name><type>Producer</type></actor>
  <fileinfo><streamdetails><video><title>not this</title></video></streamdetails></fileinfo></movie>`;
const LOCKED = `﻿<movie><title>Locked Harbor</title><lockdata>true</lockdata><plot>As I wrote it.</plot><tagline>Mine</tagline><tmdbid>620</tmdbid><year>2010</year><rating>9</rating><premiered>2010-05-06T00:00:00</premiered>
  <genre>Own Genre</genre><country>Own Land</country><studio>A</studio><studio>B</studio><studio>C</studio><studio>D</studio><studio>E</studio><director>Own Director</director><writer>One</writer><writer>Two Writers</writer>
  <actor><name>ANN ACTOR</name><role>Herself</role></actor><actor><name>Nobody Else</name></actor></movie>`;
const FILMS: File[] = [
  plain("films/Copper Moon (2001)/Copper Moon (2001) - 2160p.mkv", video(3840, 1600, { color_transfer: "smpte2084" }, [{ index: 2, codec_type: "subtitle", codec_name: "subrip", tags: { LANGUAGE: "ger" }, disposition: { forced: 1 } }])),
  plain("films/Copper Moon (2001)/Copper Moon (2001) [Director's Cut].mkv"), plain("films/Copper Moon (2001)/copper moon (2001).mp4", video(1280, 720)),
  note("films/Copper Moon (2001)/Copper Moon (2001).en.forced.srt"), note("films/Copper Moon (2001)/Copper Moon (2001) - 2160p.pt-BR.ASS"), note("films/Copper Moon (2001)/other.srt"),
  note("films/Copper Moon (2001)/movie.nfo", COPPER), note("films/Copper Moon (2001)/Folder.JPG", "x", AT + 5), note("films/Copper Moon (2001)/fanart.png"), note("films/Copper Moon (2001)/clearlogo.png", "x", AT + 9),
  plain("films/Copper Moon (2001)/Trailers/Copper Moon.mkv"), plain("films/Copper Moon (2001)/Copper Moon (2001)-trailer.mkv"),
  plain("films/Glass Orchard (2019) [tmdbid-500]/Glass Orchard (2019).mp4"), plain("films/Glass Orchard (2019) [tmdbid-500]/sample.mkv"), plain("films/Glass Orchard (2019) [tmdbid-500]/Glass Orchard.trickplay/1.mkv"),
  plain("films/Willow.Gate.1973.1080p.BluRay.x264-GROUP.mkv"), note("films/Willow.Gate.1973.1080p.BluRay.x264-GROUP.nfo", "<movie><uniqueid default=\"true\" type=\"imdb\">tt0000540</uniqueid></movie>"),
  plain("films/Box/First Zorblat 2003.avi", BROKEN), plain("films/Box/Second Zorblat (2004).mkv", video(640, 480)), note("films/Box/Second Zorblat (2004).nfo", "<movie><title>Second Zorblat</title><plot>From the NFO.</plot><actor><name>Solo</name></actor></movie>"),
  note("films/Box/poster.jpg"),
  plain("films/Locked/any name.mkv"), note("films/Locked/any name.nfo", LOCKED), note("films/Locked/poster.webp"),
  plain("films/Nobody Knows (1999)/file.1999.mkv"), note("films/Nobody Knows (1999)/poster.jpg"), note("films/Nobody Knows (1999)/movie.nfo", "<movie><plot>Only here.</plot><genre>Oddity</genre></movie>"),
  plain("films/.hidden/Hidden (2000).mkv"), plain("films/a/b/c/d/e/f/Deep Six (2006).mkv"), plain("films/a/b/c/d/e/f/g/Too Deep (2007).mkv"), note("films/read me.txt"),
];
const FILMS_WORLD: World = {
  [searchPath("movie", "Copper Moon & Sun", "2001")]: hits(hit(511, "Copper Moon & Sun", "2001-01-01")),
  [filmPath(511)]: film(511, "Copper Moon & Sun", { release_date: "2001-01-01", overview: "", tagline: "", genres: [], runtime: 0, credits: { cast: [], crew: [] } }),
  [filmPath(500)]: film(500, "Glass Orchard"), [findPath("tt0000540")]: ok({ movie_results: [{ id: 540 }], tv_results: [] }), [filmPath(540)]: film(540, "Willow Gate"), [filmPath(620)]: film(620, "Locked Harbour"),
};
const BAY = "shows/Lantern Bay (2015)";
const SHOWS: File[] = [
  note(`${BAY}/tvshow.nfo`, "<tvshow><title>Lantern Bay</title><tmdbid>600</tmdbid><plot>Lamps.</plot><actor><name>Sho Star</name><role>Boss</role></actor></tvshow>"), note(`${BAY}/poster.jpg`),
  plain(`${BAY}/Season 01/Lantern Bay S01E01 - Pilot.mkv`), plain(`${BAY}/Season 01/lantern.bay.s01e02-e03.720p.WEB.mkv`), plain(`${BAY}/Season 01/Lantern Bay - 1x04 - The Fourth.mkv`),
  note(`${BAY}/Season 01/Lantern Bay S01E01 - Pilot.nfo`, "<episodedetails><title>The Real Pilot</title><plot>It begins.</plot><rating>8.04</rating><aired>2015-09-01</aired><runtime>41.6</runtime><director>Dee Rector</director></episodedetails>"),
  note(`${BAY}/Season 01/Lantern Bay S01E01 - Pilot.en.srt`), note(`${BAY}/Season 01/metadata/Lantern Bay S01E01 - Pilot.jpg`), note(`${BAY}/Season 01/lantern.bay.s01e02-e03.720p.WEB-thumb.jpg`),
  plain(`${BAY}/Specials/Lantern Bay S00E01.mkv`), plain(`${BAY}/Staffel 2/05 - Fifth.mkv`), plain(`${BAY}/Staffel 2/E06.mkv`), plain(`${BAY}/making of.mkv`),
  plain(`${BAY}/Extras/Lantern Bay S01E09.mkv`), plain("shows/Night Ferry/Night Ferry S01E01.mkv", video(720, 576)), plain("shows/No Episodes/film.mkv"), plain("shows/loose S01E01.mkv"),
];

// ── scenarios ───────────────────────────────────────────────────────────────────────────────
const HOUR = 3_600_000, DAY = 24 * HOUR;
interface Step { do: "scan" | "fix" | "remove"; after?: number; only?: number; files?: File[]; world?: World; streaming?: boolean; item?: number; tmdb?: number | null; library?: number; sql?: string }
interface Scenario { name: string; libraries: Row[]; steps: Step[] }
const lib = (id: number, name: string, kind: string, folders: string[], extra: Row = {}): Row => ({ id, name, kind, folders, enabled: 1, ...extra });
const SCENARIOS: Scenario[] = [
  {
    name: "films",
    libraries: [lib(1, "Films", "movies", ["films"]), lib(2, "Off", "movies", ["films"], { enabled: 0 }), lib(3, "Theirs", "movies", ["0123456789abcdef0123456789abcdef"], { source: "jellyfin" })],
    steps: [
      { do: "scan", files: FILMS, world: FILMS_WORLD, streaming: true },
      { do: "scan" },
      {
        do: "scan", after: DAY + HOUR,
        // The admin chose a poster for one of them meanwhile.
        sql: "UPDATE content_meta SET artLocked = '{\"poster\":\"mine.png\",\"v\":1}', poster = 'local-art:cmovie_L4:poster:1' WHERE id = (SELECT 'movie_L' || id FROM local_items WHERE relPath LIKE 'Glass%')",
        files: [
          { path: "films/Copper Moon (2001)/copper moon (2001).mp4", gone: true }, plain("films/Copper Moon (2001)/Copper Moon (2001) [Director's Cut].mkv", video(1920, 1080, { side_data_list: [{ side_data_type: "DOVI configuration record" }] }), AT + 60),
          note("films/Copper Moon (2001)/Folder.JPG", "y", AT + 500), note("films/Copper Moon (2001)/Copper Moon (2001) - 2160p.fr.srt"), { path: "films/Willow.Gate.1973.1080p.BluRay.x264-GROUP.mkv", gone: true },
          note("films/Glass Orchard (2019) [tmdbid-500]/poster.png"), note("films/Glass Orchard (2019) [tmdbid-500]/backdrop.jpg"),
          note("films/Box/Second Zorblat (2004).nfo", "<movie><title>Second Zorblat Again</title><year>2005</year></movie>"), { path: "films/Nobody Knows (1999)/poster.jpg", gone: true },
        ],
      },
      { do: "scan", after: HOUR, files: [{ path: "films", gone: true }] },
      { do: "scan", after: HOUR, files: [...FILMS.filter((f) => !/Willow|copper moon \(2001\)\.mp4/.test(f.path)), plain("films/New Zorblat (2008)/New Zorblat (2008).mkv")] },
      { do: "scan", after: 5 * DAY, files: [plain("films/Copper Moon (2001)/copper moon (2001).mp4", video(1280, 720))] },
      { do: "scan", after: 3 * DAY },
      { do: "fix", item: 4, tmdb: 700, world: { [filmPath(700)]: film(700, "Another Moon") } },
      { do: "fix", item: 4, tmdb: null, world: FILMS_WORLD },
      { do: "fix", item: 99, tmdb: 5 },
      { do: "remove", library: 1 },
    ],
  },
  {
    name: "shows",
    libraries: [lib(4, "Shows", "series", ["shows"])],
    steps: [
      { do: "scan", files: SHOWS, world: { [showPath(600)]: show(600, "Lantern Bay"), [searchPath("tv", "Night Ferry")]: hits(showHit(601, "Night Ferry")), [showPath(601)]: show(601, "Night Ferry") } },
      { do: "scan", only: 4 },
      { do: "scan", only: 5 },
      { do: "scan", after: DAY, files: [{ path: `${BAY}/Staffel 2`, gone: true }, { path: "shows/Night Ferry", gone: true }, { path: `${BAY}/Season 01/Lantern Bay S01E01 - Pilot.nfo`, gone: true }] },
    ],
  },
  {
    // An address keeps its version until its own picture changes, also one from before `seen`; the new picture may be older.
    name: "pictures replaced",
    libraries: [lib(1, "Films", "movies", ["films"]), lib(4, "Shows", "series", ["shows"])],
    steps: [
      { do: "scan", files: [...FILMS, ...SHOWS].filter((f) => /Nobody|Glass|Season 01|tvshow/.test(f.path)).concat(note("films/Nobody Knows (1999)/fanart.jpg")) },
      { do: "scan", sql: "UPDATE local_items SET art = json_remove(art, '$.seen')" },
      { do: "scan", sql: "UPDATE media_files SET thumbSeen = NULL" },
      { do: "scan", files: [note("films/Nobody Knows (1999)/poster.jpg", "z", AT - 1000), note(`${BAY}/Season 01/metadata/Lantern Bay S01E01 - Pilot.jpg`, "another", AT - 500)] },
      { do: "scan" },
      { do: "scan", files: [note("films/Nobody Knows (1999)/fanart.jpg", "z", AT + 9)] },
    ],
  },
  {
    name: "TMDB away",
    libraries: [lib(1, "Films", "movies", ["films"])],
    steps: [
      { do: "scan", files: FILMS.filter((f) => /Nobody|Glass/.test(f.path)), world: { "*": AWAY } },
      { do: "scan", after: DAY + HOUR, world: { "*": AWAY } },
      { do: "scan", after: DAY + HOUR, world: { ...FILMS_WORLD, [searchPath("movie", "Nobody Knows", "1999")]: hits(hit(800, "Nobody Knows", "1999-02-02")), [filmPath(800)]: film(800, "Nobody Knows") } },
      { do: "scan", after: HOUR, files: [note("films/Nobody Knows (1999)/movie.nfo", "<movie><title>Nobody Knows It</title></movie>")], world: { "*": AWAY } },
    ],
  },
];

// ── the pure parts ──────────────────────────────────────────────────────────────────────────
const TITLES = [
  "Inside Zorblat (2010)", "Inside Zorblat (2010) [tmdbid-27205]", "Zorblat {imdb-tt1375666} (2010) extra", "{TMDB = 12} Zorblat", "[ tmdbid=7 ]", "Zorblat.2010.1080p.BluRay.x264-GROUP", "2012.2009.mkv", "2012", "1917 (2019)", " 1999 night",
  "Zorblat 1984 2020 part", "Blade.Zorblat.2049.2017.2160p", "Zorblat - ", "Zorblat -", "a - -", "  Zorblat   of  Moon ", "Zorblat 4K HDR", "4K Zorblat", "UHD", "[Group] Zorblat", "[[[[", "[a{b]c}", "Zorblat (1899)", "Zorblat (20100)", "Zorblat_x_2001_x",
  "Zorblat 2001 x", "Zorblat hdr10+ cut", "webcam zorblat", "Zorblat web-dl", "Zorblat DTS-HD", "ſorblat dtſ film", "Zorblat 2001\u0085x", "", " ", "…", "Zorblat [tmdbid-0]", "Zorblat [imdbid-TT12]", "映画 2003 1080p", "Zorblat (2010) (2011)", "Zorblat\t-\t", "x.264", "h 264 zorblat h 264",
];
const VERSIONS: [string, string][] = [["Film (2010) - 2160p", "Film (2010)"], ["Film (2010) [Cut]", "film (2010)"], ["Film (2010)", "Film (2010)"], ["Film (2010)- .[A][B]", "Film (2010)"], ["Other", "Film"], ["İz - 4K", "İz"], ["Film [a\nb]", "Film"], ["Film [x] ", "Film"], ["Films", "Film"]];
const SUBTITLES: [string, string][] = [["Film.en.srt", "Film"], ["film.EN.forced.srt", "Film"], ["Film.sdh.eng.srt", "Film"], ["Film.pt-BR.srt", "Film"], ["Film.srt", "Film"], ["Other.srt", "Film"], ["Film.hi.cc.srt", "Film"], ["Filmen.srt", "Film"], ["Film.german.fr.srt", "Film"], ["İ.tr.srt", "İ"], ["Film.eſ.srt", "Film"]];
const SEASONS = ["Season 1", "season 01", "Season 00", "Specials", "special", "Extras Season", "Staffel.3", "Saison-4", "temporada_5", "S06", "s1234", "Series 7", "Season", "Season 1b", " Stagione 8 ", "ſeason 1", "Season 9", "Book 1"];
const EPISODES: [string, number | null][] = [
  ["Show S01E02 - Diversity", null], ["show.s1e2e3.title.here.1080p.web", null], ["Show S01E02-E03", null], ["Show S01E02-03 Two Parts", null], ["Show S01 E02", null], ["Show.S01_E02 - 720p", null], ["Show 1x02 - Name", null], ["Show 01x02-03", null], ["Show 1920x1080", null],
  ["E05", 2], ["Ep 5 - Five", 2], ["Episode_12", 2], ["05 - Title", 2], ["05", 3], ["1234 x", 2], ["005.Title.x264", 2], ["05Title", 2], ["Title", 2], ["Show S01E02 – Dash", null], ["Show S01E02 - 12", null], ["Show S01E02 a.b c", null], ["XS01E02", null], ["Show S0001E1", null], ["Show S01E12345", 1], ["Show S01E02 E", null], ["", 1], ["S01E02 1080p", null],
];
const FILES = ["a.mkv", "a.MKV", ".mkv", "a.b", "a.", "..", "..mkv", "trailer.mp4", "a-trailer.mp4", "a_Sample.mkv", "atrailer.mp4", "a.scene.avi", "a ſcene.avi", "a-deletedscene.ts", "sample.mkv", "a.mKv", "x.srt", "short", "a.short"];
const NFOS = [
  COPPER, LOCKED, "", "no xml", "<movie></movie>", "<title> </title><title>Second</title>", "<title lang='en'>With Attribute</title>", "<titles>No</titles>", "<title>Open", "<TITLE>Upper</title>", "<title>&lt;b&gt; &#65;&#x42;&#x1F600; &unknown; &#a; &#41a; &AMP; &amp;amp;</title>",
  "<title><![CDATA[a]]> &amp; <![CDATA[b]]></title>", "<actor><name>A &amp;amp; B</name><sortorder>2.5</sortorder></actor><actor><name>C</name><order>-1</order></actor><actor><name>D</name><order>x</order></actor><actor><role>no name</role></actor><actor><name>G</name><type>GuestStar</type></actor>",
  "<rating>7,5</rating><runtime>1h</runtime>", "<rating>11</rating><runtime>0</runtime>", "<rating>0x5</rating><runtime> 1e2 </runtime>", "<rating>6.25</rating><runtime>12.5</runtime>", "<rating>1.005</rating>", "<ratings><rating>5</rating></ratings>", "<year>20</year><premiered>2001-02-03</premiered>", "<aired>2001-02-03 10:00</aired>", "<releasedate>03.02.2001</releasedate>",
  "<id>tt123</id>", "<id>123</id>", "<imdb_id>tt9</imdb_id><tvdbid>55</tvdbid>", "<uniqueid type='tmdb'>12</uniqueid><tmdbid>13</tmdbid>", "<uniqueid type=\"tmdb\"> </uniqueid><tmdbid>13</tmdbid>", "<uniqueid type=\"tvdb\" default=\"true\">\n 77 \n</uniqueid>", "<uniqueid type=\"imdb\">tt1<b/></uniqueid>",
  "<set>Plain Set</set>", "<set><overview>x</overview></set>", "<set><name>Named</name></set>", "<genre>A/B / C</genre><genre>/</genre><genre>a</genre>", "<writer>W</writer><credits>W</credits><credits>V</credits>", "<plot></plot><outline>Out</outline>", "<mpaa>rated R</mpaa>", "<mpaa>Rated</mpaa>", "<lockdata> TRUE </lockdata>", "<lockdata>false</lockdata>",
  "<art><title>no</title></art><title>yes</title>", "<fileinfo><title>no</title>", "<actor><actor><name>In</name></actor><title>After</title>", " <title> Nbsp </title>", "<ſet>x</ſet><titKe>x</title>", "<title\n>New Line</title>", "<originaltitle>O</originaltitle><tagline>T</tagline>",
];
const PROBES: any[] = [
  {}, { streams: null, format: {} }, { streams: [{ codec_type: "video", codec_name: "mjpeg", width: 1, height: 1, disposition: { attached_pic: 1 } }, { index: 1, codec_type: "video", codec_name: "h264", width: 1920, height: 800, color_transfer: "arib-std-b67" }], format: { format_name: "mov,mp4", duration: "x" } },
  { streams: [{ index: 0, codec_type: "video", codec_tag_string: "dvh1", color_transfer: "smpte2084" }], format: { format_name: "", duration: "" } }, { streams: [{ codec_type: "audio" }, { index: 2, codec_type: "audio", codec_name: null, channels: 0, tags: { language: "", LANGUAGE: "fra", TITLE: "T" }, disposition: { default: 1, forced: 1 } }], format: { duration: "12" } },
  { streams: [{ index: 0, codec_type: "video", codec_name: "hevc", width: 3840, height: 2160, side_data_list: [{ side_data_type: "Dolby Vision RPU" }] }, { index: 1, codec_type: "data" }, { index: 3, codec_type: "subtitle", codec_name: "ass", tags: { language: "ger", title: "Signs" } }], format: { format_name: "mpegts", duration: "0.000001" } },
];
const SIZES: [number | null, number | null][] = [[3840, 2160], [3200, 1], [1, 1800], [1920, 800], [1700, 1], [1, 1000], [1280, 720], [1200, 1], [1, 700], [640, 480], [0, 5], [null, 5], [5, null]];

const TABLES: Record<string, string> = {
  libraries: "id", local_items: "id", media_files: "id", content_meta: "id", content_genres: "contentId, id", content_countries: "contentId, id", content_themes: "contentId, id", people: "id", title_people: "titleKey, rowid",
};

async function main() {
  const { initDB, databasePath } = await import("../../../src/db");
  await initDB();
  const { loadSettings, saveSetting } = await import("../../../src/config/settings");
  await loadSettings();
  const scanner = await import("../../../src/content/library/scanner");
  const naming = await import("../../../src/content/library/naming");
  const { parseNfoFull } = await import("../../../src/content/library/nfo");
  const { probeFile, resolutionLabel } = await import("../../../src/content/library/probe");
  const { clearXtreamMem } = await import("../../../src/services/xtreamCache");
  const { streamTracker } = await import("../../../src/services/StreamTracker");
  await saveSetting("tmdbToken", "made-up");
  await saveSetting("imdbMatching", false);

  const sqlite3 = ((await import("sqlite3")) as any).default;
  const raw = await new Promise<any>((yes, no) => { const db = new sqlite3.Database(databasePath, (e: any) => (e ? no(e) : yes(db))); });
  raw.configure("busyTimeout", 5000);
  const q = (sql: string, args: any[] = []) => new Promise<Row[]>((yes, no) => raw.all(sql, args, (e: any, rows: Row[]) => (e ? no(e) : yes(rows))));
  await q("PRAGMA foreign_keys=OFF");

  // From here on paths are Linux's, and so is the order of a folder's names.
  for (const name of ["join", "relative", "basename", "extname"] as const) (path as any)[name] = path.posix[name];
  const readdir = fs.promises.readdir as any;
  (fs.promises as any).readdir = async (dir: string, options: any) => {
    const found = await readdir(dir, options);
    const name = (e: any) => Buffer.from(typeof e === "string" ? e : e.name);
    return found.sort((a: any, b: any) => Buffer.compare(name(a), name(b)));
  };

  const isTag = (t: string) => t.startsWith("content_") && t !== "content_meta";
  const dump = async () => {
    const out: Record<string, Row[]> = {};
    for (const [t, order] of Object.entries(TABLES)) {
      const rows = await q(`SELECT * FROM \`${t}\` ORDER BY ${order}`);
      out[t] = rows.map((r) => Object.fromEntries(Object.entries(r).filter(([k, v]) => v !== null && !(k === "id" && isTag(t))).map(([k, v]) => [k, k === "probeError" ? "an error" : typeof v === "string" ? v.split(disk).join("@") : v])));
    }
    return out;
  };
  const change = (files: File[]) => {
    for (const f of files) {
      const file = `${disk}/${f.path}`;
      if (f.gone) { fs.rmSync(file, { recursive: true }); continue; }
      fs.mkdirSync(path.posix.dirname(file), { recursive: true });
      fs.writeFileSync(file, f.text!);
      fs.utimesSync(file, f.at!, f.at!);
    }
  };

  const scenarios: any[] = [];
  for (const s of SCENARIOS) {
    for (const t of [...Object.keys(TABLES), "xtream_cache", "sqlite_sequence"]) await q(`DELETE FROM \`${t}\``);
    clearXtreamMem();
    fs.rmSync(disk, { recursive: true, force: true });
    fs.mkdirSync(disk);
    clock = START;
    const date = new RealDate(START).toISOString().replace("T", " ").replace("Z", " +00:00");
    for (const l of s.libraries) {
      const folders = JSON.stringify(l.source ? l.folders : l.folders.map((f: string) => `${disk}/${f}`));
      await q("INSERT INTO libraries (id, name, kind, source, folders, enabled, createdAt, updatedAt) VALUES (?, ?, ?, ?, ?, ?, ?, ?)", [l.id, l.name, l.kind, l.source ?? null, folders, l.enabled, date, date]);
    }
    let known = await dump();
    const recorded: any = { name: s.name, before: known, steps: [] };
    for (const step of s.steps) {
      clock += (step.after ?? 0) + 61_000;
      begun = clock;
      asks = []; probes = []; world = { ...step.world };
      change(step.files ?? []);
      if (step.sql) await q(step.sql);
      (streamTracker as any).count = () => (step.streaming ? 1 : 0);
      let said: any;
      if (step.do === "scan") said = (await scanner.scanLibraries(step.only)).split(disk).join("@");
      else if (step.do === "fix") said = (await scanner.fixMatch(step.item!, step.tmdb!))?.matchedTmdbId ?? null;
      else said = (await scanner.removeLibraryContent(step.library!)) ?? null;
      const now = await dump();
      const after = Object.fromEntries(Object.entries(now).filter(([t, rows]) => JSON.stringify(rows) !== JSON.stringify(known[t])));
      const { world: _, ...told } = step;
      recorded.steps.push({ ...told, now: begun, asks, probes, said, after });
      known = now;
    }
    scenarios.push(recorded);
  }

  const pure: any = {
    titles: TITLES.map((t) => [t, naming.parseTitle(t)]),
    versions: VERSIONS.map(([a, b]) => [a, b, naming.versionLabelFor(a, b)]),
    subtitles: SUBTITLES.map(([a, b]) => [a, b, naming.parseSubtitleName(a, b)]),
    seasons: SEASONS.map((n) => [n, naming.seasonFromFolder(n)]),
    episodes: EPISODES.map(([n, hint]) => [n, hint, naming.parseEpisode(n, hint)]),
    files: FILES.map((n) => [n, naming.isVideoFile(n), naming.isExtraFile(n)]),
    nfos: NFOS.map((x) => [x, JSON.stringify(parseNfoFull(x))]),
    sizes: SIZES.map(([w, h]) => [w, h, resolutionLabel(w, h)]),
    probes: [],
  };
  for (const p of PROBES) {
    says = JSON.stringify(p);
    const got = await probeFile("/x.mkv");
    pure.probes.push([p, { ...got, audioTracks: JSON.stringify(got.audioTracks), subtitleTracks: JSON.stringify(got.subtitleTracks) }]);
  }

  const text = JSON.stringify({ scenarios, pure }) + "\n";
  if ([folder, disk, "pc-gen-", os.userInfo().username].some((own) => text.includes(own))) throw new Error("a path of this machine was recorded");
  const file = `${here}/library-scan.json`;
  fs.writeFileSync(file, text);
  console.log(`library-scan.json: ${fs.statSync(file).size} bytes`);
  for (const s of scenarios) for (const [i, x] of s.steps.entries()) console.log(`  ${s.name} ${i} ${x.do}: ${x.asks.length} questions, ${x.probes.length} probed; ${JSON.stringify(x.said)}; ${Object.keys(x.after).join(" ")}`);
  await new Promise<void>((yes) => raw.close(() => yes()));
}

main().then(() => { try { fs.rmSync(folder, { recursive: true, force: true }); } catch { /* Windows holds the database */ } process.exit(0); }, (e) => { console.error(e); process.exit(1); });
