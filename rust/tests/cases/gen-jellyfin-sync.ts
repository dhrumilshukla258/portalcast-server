// Writes rust/tests/cases/jellyfin-sync.json: what Node asks a Jellyfin server when it reads its libraries, and
// what that leaves in the database (content/library/jellyfinSync.ts, jellyfin.ts, called by scanner.ts). Each
// scenario is a small stand-in Jellyfin with invented titles and a list of steps with changes between them; per
// step the questions with their answers, TMDB's too, the line it said and the tables that changed. All but the
// first scenario begin with the step in `fresh`, recorded once. Where a step is marked
// `differs` Rust does otherwise on purpose: Node loses titles there, or gives one the progress of another. What
// Rust must do is in `keeps` (files and what is in their rows), else nothing may be gone. Then the pure parts: how one item
// is read, and which pages are asked for. rust/crates/library/src/jellyfin_sync.rs takes the same.
// Nothing leaves this process, and time passes only in the pauses of src/content.
// Run: node scripts/in-temp.mjs rust/tests/cases/gen-jellyfin-sync.ts
import "./provider-stand-in"; // first: from here on no connection leaves this machine
import axios from "axios"; // the instance src/ uses (an `import()` gives another one)
import fs from "fs";
import os from "os";
import path from "path";

const folder = fs.mkdtempSync(path.join(os.tmpdir(), "pc-gen-jellyfin-sync-"));
process.env.TZ = "UTC";
process.env.JWT_SECRET = `made-up-${Math.random()}-${Math.random()}-${Math.random()}`;
process.env.SQLITE_DB_PATH = folder;
for (const name of ["TMDB_API_READ_TOKEN", "OMDB_API_KEY"]) delete process.env[name];
const KEY = `made-up-${Math.random()}`;
process.env.JELLYFIN_URL = "http://jellyfin.invalid:8096/";
process.env.JELLYFIN_API_KEY = KEY;
const here = path.dirname(new URL(import.meta.url).pathname.replace(/^\/([A-Za-z]:)/, "$1"));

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
globalThis.fetch = (async () => { throw new Error("a generator tried to reach the network"); }) as any;

// ── TMDB ────────────────────────────────────────────────────────────────────────────────────
type Row = Record<string, any>;
const EXTRA = "&include_image_language=null,en";
const details = (kind: "movie" | "tv", id: number) => `/${kind}/${id}?append_to_response=${kind === "movie" ? "credits,videos,keywords,images,external_ids,release_dates" : "credits,videos,keywords,images,external_ids,content_ratings,aggregate_credits"}${EXTRA}`;
const tmdbFilm = (id: number, title: string) => ({
  id, title, original_title: title, release_date: "2019-03-04", original_language: "en", overview: `What happens in "${title}".`, poster_path: `/p${id}.jpg`, backdrop_path: `/b${id}.jpg`,
  genres: [{ id: 18, name: "Drama" }], production_countries: [{ iso_3166_1: "CA", name: "Canada" }], vote_average: 7.36, vote_count: 812, imdb_id: null,
  credits: { cast: [{ id: 11, name: "Ann Actor", character: "Lead", order: 0, gender: 1, profile_path: "/ann.jpg" }], crew: [{ id: 13, name: "Dee Rector", job: "Director", gender: 0 }] },
  videos: { results: [] }, keywords: { keywords: [] }, images: { backdrops: [], logos: [] }, release_dates: { results: [] }, runtime: 101, tagline: "Look again", production_companies: [{ name: "Studio One" }],
});
const tmdbShow = (id: number, name: string) => ({
  id, name, original_name: name, first_air_date: "2015-09-01", original_language: "en", overview: `About ${name}.`, poster_path: `/p${id}.jpg`, backdrop_path: null, genres: [], origin_country: ["IN"],
  vote_average: 8, vote_count: 9, external_ids: { imdb_id: null }, created_by: [], credits: { cast: [], crew: [] }, aggregate_credits: { cast: [] }, videos: { results: [] }, keywords: { results: [] },
  images: { backdrops: [], logos: [] }, content_ratings: { results: [] }, episode_run_time: [42], networks: [],
});
const TMDB: Row = {
  [details("movie", 500)]: tmdbFilm(500, "Glass Orchard"), [details("movie", 540)]: tmdbFilm(540, "Night Ferry"), [details("movie", 560)]: tmdbFilm(560, "Willow Gate"), [details("tv", 600)]: tmdbShow(600, "Lantern Bay"),
  "/find/tt0000540?external_source=imdb_id": { movie_results: [{ id: 540 }], tv_results: [] },
  "/search/movie?query=Willow%20Gate&language=en-US&year=1973": { page: 1, results: [{ id: 560, title: "Willow Gate", original_title: "Willow Gate", release_date: "1973-01-01", popularity: 5 }] },
};
let asks: Row[] = [];
let begun = clock;
(axios as any).get = async (url: string) => {
  const tmdb = "https://api.themoviedb.org/3";
  if (!url.startsWith(tmdb)) throw new Error(`asked outside: ${url}`);
  const ask = url.slice(tmdb.length);
  const json = TMDB[ask] ?? (ask.startsWith("/search/") ? { page: 1, results: [] } : ask.startsWith("/find/") ? { movie_results: [], tv_results: [] } : ask === "/configuration" ? { images: {} } : undefined);
  asks.push({ at: clock - begun, ask, ...(json ? { json } : { status: 404 }) });
  if (!json) throw Object.assign(new Error("status 404"), { response: { status: 404 } });
  return { data: structuredClone(json) };
};

// ── the stand-in Jellyfin ───────────────────────────────────────────────────────────────────
interface Home { libraries: Row[]; items: Record<string, Record<string, Row[]>> }
/** `when`: which question; then what comes instead of its answer. `keep`: only so many items, of the same total. */
interface Trouble { when: string; status?: number; away?: boolean; json?: any; keep?: number }
let home: Home = { libraries: [], items: {} };
let trouble: Trouble[] = [];
let questions: Row[] = [];
async function jellyfin(input: any, init: any): Promise<Response> {
  const url = String(input), base = "http://jellyfin.invalid:8096";
  if (!url.startsWith(`${base}/`) || url.includes(KEY)) throw new Error("a wrong address");
  if (init.redirect !== "error" || init.method !== "GET" || !init.headers.Authorization.includes(`Token="${KEY}"`) || init.headers["X-Emby-Token"] !== KEY) throw new Error("a wrong question");
  const ask = url.slice(base.length), at = new URL(url);
  const wrong = trouble.find((t) => ask.includes(t.when));
  let json: any;
  if (at.pathname === "/Library/VirtualFolders") json = home.libraries;
  else {
    const all = home.items[at.searchParams.get("ParentId")!]?.[at.searchParams.get("IncludeItemTypes")!]
      // A library it does not know: everything on the server.
      ?? Object.values(home.items).flatMap((one) => one[at.searchParams.get("IncludeItemTypes")!] ?? []);
    const start = Number(at.searchParams.get("StartIndex")), limit = Number(at.searchParams.get("Limit"));
    json = { Items: all.slice(start, start + limit).slice(0, wrong?.keep ?? limit), TotalRecordCount: all.length, StartIndex: start };
  }
  if (wrong?.away) { questions.push({ ask, error: "fetch failed" }); throw new Error("fetch failed"); }
  if (wrong?.status) { questions.push({ ask, status: wrong.status }); return new Response("no", { status: wrong.status }); }
  if (wrong && "json" in wrong) json = wrong.json;
  questions.push({ ask, json: structuredClone(json) });
  return Response.json(json);
}

const id = (n: number) => n.toString(16).padStart(32, "0");
const FILMS = "a".repeat(32), SHOWS = "b".repeat(32), NEW_FILMS = "c".repeat(32), NEW_SHOWS = "d".repeat(32);
const picture = (Codec: string, Width: number, Height: number, more: Row = {}) => ({ Type: "Video", Codec, Index: 0, Width, Height, VideoRangeType: "SDR", ...more });
const sound = (Codec: string, Index = 1, more: Row = {}) => ({ Type: "Audio", Codec, Index, Language: "eng", Channels: 6, IsDefault: true, ...more });
const source = (n: number, Path: string, more: Row = {}) => ({ Id: id(n), Path, Container: "mkv", Size: 1000 + n, RunTimeTicks: 54_002_500_000, MediaStreams: [picture("h264", 1920, 800), sound("ac3")], ...more });
const LIBRARIES = [
  { Name: "Films", ItemId: FILMS, CollectionType: "movies" }, { Name: "Shows", ItemId: SHOWS, CollectionType: "tvshows" },
  { Name: "Music", ItemId: "e".repeat(32), CollectionType: "music" }, { Name: "Mixed", ItemId: "f".repeat(32) }, { Name: "Odd", ItemId: "../x", CollectionType: "movies" },
];
/** `n`: added to every id: the server made its items anew. */
const films = (n = 0): Row[] => [
  { Id: id(n + 1), Name: "Copper Moon", Type: "Movie", ProductionYear: 2001, Overview: "A moon of copper.", OfficialRating: "PG", MediaSources: [source(n + 2, "/data/films/Copper Moon.mkv")] },
  {
    Id: id(n + 3), Name: "Glass Orchard", Type: "Movie", ProductionYear: 2019, OriginalTitle: "Glasgarten", Overview: "Trees of glass.", Taglines: ["Mind the fruit"], PremiereDate: "2019-03-04T00:00:00.0000000Z", CommunityRating: 7.25,
    RunTimeTicks: 54_002_500_000, ProviderIds: { Tmdb: "500", Tvdb: "77" }, Genres: ["Drama", "Mystery"], ProductionLocations: ["Canada"], Studios: [{ Name: "Studio One" }, { Name: "" }], LockData: true,
    People: [{ Name: "Ann Actor", Role: "The Gardener", Type: "Actor" }, { Name: "Ben Player", Type: "Actor" }, { Name: "Dee Rector", Type: "Director" }, { Name: "Wes Writer", Type: "Writer" }, { Name: "", Type: "Actor" }],
    ImageTags: { Primary: "tag-1", Logo: "tag-2" }, BackdropImageTags: ["tag-3"],
    MediaSources: [source(n + 4, "/data/films/Glass Orchard (2019)/Glass Orchard (2019).mkv", { MediaStreams: [
      picture("hevc", 3840, 1600, { VideoRangeType: "DOVIWithHDR10" }), sound("eac3"), sound("aac", 2, { IsDefault: false, Channels: 2, Title: "Comment" }), { Type: "Subtitle", Codec: "subrip", Language: "eng", Index: 3 },
      { Type: "Subtitle", Codec: "srt", Language: "fre", Index: 4, IsExternal: true, IsForced: true }] })],
  },
  { Id: id(n + 5), Name: "Night Ferry", Type: "Movie", ProviderIds: { Imdb: "tt0000540" }, MediaSources: [source(n + 6, "D:\\Films\\Night Ferry\\Night Ferry.avi", { Container: "avi", MediaStreams: [] })] },
  { Id: id(n + 7), Name: "Willow Gate", Type: "Movie", ProductionYear: 1973, MediaSources: [
    source(n + 8, "/data/films/Willow Gate (1973)/Willow Gate (1973) - Long.mkv", { Name: "Long" }), source(n + 9, "/data/films/Willow Gate (1973)/Willow Gate (1973).mp4", { Name: " ", Container: "mov,mp4", MediaStreams: [picture("h264", 1280, 720), sound("aac")] })] },
  { Id: id(n + 10), Name: "No File", Type: "Movie", MediaSources: [] },
  { Id: id(n + 11), Name: "Not Yet", Type: "Movie", LocationType: "Virtual", MediaSources: [source(n + 12, "/x.mkv")] },
];
const shows = (n = 0): Row[] => [
  { Id: id(n + 20), Name: "Lantern Bay", Type: "Series", ProductionYear: 2015, ProviderIds: { Tmdb: "600" }, ImageTags: { Primary: "tag-4" }, People: [{ Name: "Sho Star", Role: "Boss", Type: "Actor" }] },
  { Id: id(n + 21), Name: "Empty Harbor", Type: "Series" },
];
const episode = (n: number, at: number, season: number | null, number: number | null, more: Row = {}) => ({
  Id: id(n + at), Name: `Part ${at}`, Type: "Episode", SeriesId: id(n + 20), ...(season === null ? {} : { ParentIndexNumber: season }), ...(number === null ? {} : { IndexNumber: number }),
  MediaSources: [source(n + at + 50, `/data/shows/Lantern Bay/S${season}/Part ${at}.mkv`)], ...more,
});
const episodes = (n = 0): Row[] => [
  episode(n, 30, 1, 1, { Overview: "It begins.", CommunityRating: 8.04, PremiereDate: "2015-09-01T00:00:00.0000000Z", RunTimeTicks: 24_960_000_000, People: [{ Name: "Dee Rector", Type: "Director" }], ImageTags: { Primary: "tag-5" } }),
  episode(n, 31, 1, 2, { IndexNumberEnd: 3 }), episode(n, 32, 0, 1), episode(n, 33, null, 4), episode(n, 34, 1, null), episode(n, 35, 1, 5, { LocationType: "Virtual" }), episode(n, 36, 1, 6, { SeriesId: id(n + 99) }),
];
const all = (n = 0, change: (h: Home) => void = () => {}): Home => {
  const h: Home = { libraries: structuredClone(LIBRARIES), items: { [FILMS]: { Movie: films(n) }, [SHOWS]: { Series: shows(n), Episode: episodes(n) } } };
  change(h);
  return h;
};

// ── scenarios ───────────────────────────────────────────────────────────────────────────────
const HOUR = 3_600_000, DAY = 24 * HOUR;
interface Step { name: string; after?: number; home?: Home; trouble?: Trouble[]; only?: number; differs?: boolean; keeps?: [number, Row][] }
/** `before`: what is there; none: what the step in `fresh` leaves. */
interface Scenario { name: string; before?: Record<string, Row[]>; steps: Step[] }
const date = (ms: number) => new RealDate(ms).toISOString().replace("T", " ").replace("Z", " +00:00");
const dated = { createdAt: date(START - 90 * DAY), updatedAt: date(START - 90 * DAY) };
const FOLDERS: Record<string, Row[]> = {
  libraries: [{ id: 1, name: "Disk", kind: "movies", folders: '["/media/films"]', enabled: 1, ...dated }],
  local_items: [
    { id: 5, libraryId: 1, kind: "movie", root: "/media/films", relPath: "Glass Orchard (2019)", name: "Glass Orchard", year: "2019", tmdbIdHint: 500, matchedTmdbId: 500, matchedAt: date(START - 9 * DAY), ...dated },
    { id: 6, libraryId: 1, kind: "movie", root: "/media/films", relPath: "Copper Moon.mkv", name: "Copper Moon", matchedAt: date(START - 2 * HOUR), ...dated },
    { id: 7, libraryId: 1, kind: "movie", root: "/media/films", relPath: "Only Here.mkv", name: "Only Here", ...dated },
  ],
  media_files: [
    { id: 11, itemId: 5, libraryId: 1, root: "/media/films", relPath: "Glass Orchard (2019)/Glass Orchard (2019).mkv", size: 5, mtimeMs: 1, versionLabel: "2160p", keyframes: "[0,5]", probedAt: date(START - 9 * DAY), ...dated },
    { id: 12, itemId: 5, libraryId: 1, root: "/media/films", relPath: "Glass Orchard (2019)/Glass Orchard (2019) - Short.mkv", size: 5, mtimeMs: 1, versionLabel: "Short", probedAt: date(START - 9 * DAY), ...dated },
    { id: 13, itemId: 6, libraryId: 1, root: "/media/films", relPath: "Copper Moon.mkv", size: 5, mtimeMs: 1, probedAt: date(START - 9 * DAY), ...dated },
    { id: 14, itemId: 7, libraryId: 1, root: "/media/films", relPath: "Only Here.mkv", size: 5, mtimeMs: 1, probedAt: date(START - 9 * DAY), ...dated },
  ],
};
const first: Step = { name: "first", home: all() };
const SCENARIOS: Scenario[] = [
  {
    name: "a year of it",
    before: FOLDERS,
    steps: [
      first,
      { name: "the same again", after: HOUR },
      {
        name: "renamed", after: HOUR,
        home: all(0, (h) => {
          Object.assign(h.items[FILMS].Movie[1], { Name: "The Glass Orchard", ProductionYear: 2020, ImageTags: { Primary: "tag-9" }, LockData: false });
          Object.assign(h.items[SHOWS].Episode[1], { Name: "Two at Once", ImageTags: { Primary: "tag-8" } });
          h.libraries[0].Name = "All Films";
        }),
      },
      { name: "made anew, with other ids", after: HOUR, home: all(4096) },
      { name: "the key is refused", after: HOUR, trouble: [{ when: "/", status: 401 }] },
      { name: "the key is refused for the items", after: HOUR, trouble: [{ when: "/Items", status: 403 }] },
      { name: "no libraries' answer", after: HOUR, trouble: [{ when: "/Library", status: 502 }], differs: true },
      { name: "no episodes' answer", after: HOUR, trouble: [{ when: "=Episode", status: 500 }] },
      { name: "no shows' answer", after: HOUR, trouble: [{ when: "=Series", away: true }] },
      { name: "away", after: HOUR, trouble: [{ when: "/", away: true }] },
      { name: "empty", after: 9 * DAY, home: all(4096, (h) => { h.items = {}; }) },
      { name: "a film and an episode are gone", after: HOUR, home: all(4096, (h) => { h.items[FILMS].Movie.splice(2, 1); h.items[SHOWS].Episode.splice(1, 1); }) },
      { name: "for a week", after: 8 * DAY },
      { name: "a new version, and the shows' library is gone", after: HOUR, home: all(4096, (h) => {
        h.items[FILMS].Movie[0].MediaSources.push(source(5000, "/data/films/Copper Moon - 4K.mkv", { Name: "4K", MediaStreams: [picture("av1", 3840, 2160, { VideoRangeType: "HLG" })] }));
        h.libraries.splice(1, 1);
      }) },
    ],
  },
  { name: "a short page of films", steps: [first, { name: "short", after: HOUR, trouble: [{ when: "=Movie", keep: 2 }], differs: true }] },
  { name: "a short page of shows", steps: [first, { name: "short", after: HOUR, trouble: [{ when: "=Series", keep: 0 }] }] },
  { name: "a short page of episodes", steps: [first, { name: "short", after: HOUR, trouble: [{ when: "=Episode", keep: 1 }], differs: true }] },
  { name: "shows without episodes", steps: [first, { name: "none", after: HOUR, home: all(0, (h) => { h.items[SHOWS].Episode = []; }), differs: true }] },
  { name: "an answer without a list", steps: [first, { name: "none", after: HOUR, trouble: [{ when: "=Episode", json: {} }], differs: true }] },
  { name: "films without files", steps: [first, { name: "none", after: HOUR, home: all(0, (h) => { for (const f of h.items[FILMS].Movie) f.MediaSources = []; }), differs: true }] },
  { name: "libraries with other ids", steps: [first, { name: "other ids", after: HOUR, differs: true, home: all(0, (h) => {
    h.libraries[0].ItemId = NEW_FILMS; h.libraries[1].ItemId = NEW_SHOWS;
    h.items = { [NEW_FILMS]: h.items[FILMS], [NEW_SHOWS]: h.items[SHOWS] };
  }) }] },
  { name: "other ids in another place", steps: [first, { name: "moved", after: HOUR, differs: true, home: JSON.parse(JSON.stringify(all(4096)).replaceAll("/data/", "/srv/media/").replaceAll("D:\\\\Films", "/srv/media/films")) }] },
];

const film = (n: number, Name: string, ProductionYear: number, Path: string): Row => ({ Id: id(n), Name, Type: "Movie", ProductionYear, MediaSources: [source(n + 50, Path)] });
const onDisk = (item: number, file: number, relPath: string, year: string | null): Record<string, Row> => ({
  item: { id: item, libraryId: 1, kind: "movie", root: "/media/films", relPath, name: relPath.slice(0, -4), year, matchedAt: date(START - HOUR), ...dated },
  file: { id: file, itemId: item, libraryId: 1, root: "/media/films", relPath, size: 5, mtimeMs: 1, probedAt: date(START - DAY), ...dated },
});
const DISK = [onDisk(5, 11, "Silver Pine.mkv", null), onDisk(6, 12, "Grey Heron.mkv", "1999"), onDisk(7, 13, "Red Kite.mkv", null)];
const twoInOne = (n: number): Home => ({
  libraries: [LIBRARIES[1]],
  items: { [SHOWS]: { Series: shows(n).slice(0, 1), Episode: [1, 2].map((number) => episode(n, 29 + number, 1, number, { MediaSources: [source(n + 80 + number, "/data/shows/Lantern Bay/S1/Double.mkv")] })) } },
});
SCENARIOS.push(
  { name: "a library the server does not name", steps: [first, { name: "everything instead", after: HOUR, only: 1, differs: true, home: all(0, (h) => {
    h.libraries[0].ItemId = NEW_FILMS;
    h.items = { [NEW_FILMS]: { Movie: [...films(), film(80, "Private Lake", 2011, "/data/private/Private Lake.mkv")] } };
  }) }] },
  {
    name: "the same name twice",
    before: { libraries: FOLDERS.libraries, local_items: DISK.map((d) => d.item), media_files: DISK.map((d) => d.file) },
    steps: [{
      name: "first", differs: true,
      home: { libraries: [LIBRARIES[0]], items: { [FILMS]: { Movie: [
        film(1, "Grey Heron", 2021, "/data/films/Grey Heron.mkv"), film(2, "Red Kite", 2010, "/data/films/Red Kite (2010)/Red Kite.mkv"),
        film(3, "Silver Pine", 2021, "/data/films/Silver Pine (2021)/Silver Pine.mkv"), film(4, "Silver Pine", 1984, "/data/films/Silver Pine.mkv"),
      ] } } },
      keeps: [[11, { remotePath: "/data/films/Silver Pine.mkv", itemId: 5 }], [12, { root: "/media/films", itemId: 6 }], [13, { root: "/media/films", itemId: 7 }]],
    }],
  },
  { name: "two episodes in one file", before: {}, steps: [
    { name: "first", home: twoInOne(0) },
    { name: "made anew, with other ids", after: HOUR, home: twoInOne(4096), differs: true, keeps: [[1, { episode: 1, itemId: 1, missingSince: null }], [2, { episode: 2, itemId: 1, missingSince: null }]] },
  ] },
);

// ── the pure parts ──────────────────────────────────────────────────────────────────────────
const ITEMS: Row[] = [
  ...films(), ...shows(), ...episodes().slice(0, 2), { Id: id(1), Name: "" }, { Id: id(1), Name: "Zorblat", OriginalTitle: "Zorblat", Overview: "", Taglines: [], ProductionYear: 0, CommunityRating: 0, RunTimeTicks: 0, ProviderIds: { tmdb: "12", imdb: "tt9" } },
  { Id: id(1), Name: "Zorblat", ProviderIds: { Tmdb: "x", Imdb: "nm1", Tvdb: "" }, CommunityRating: 6.349999904632568, PremiereDate: "2001-02-03", RunTimeTicks: 1, BackdropImageTags: [], ImageTags: {} }, { Id: id(1), Name: "Zorblat", ProviderIds: { Tmdb: "-5" }, BackdropImageTags: ["only"] },
  { Id: id(1), Name: "Zorblat", ProviderIds: { Tmdb: " 0x10 " }, ImageTags: { Logo: "é" }, CommunityRating: 7.05, RunTimeTicks: 900_000_000 }, { Id: id(1), Name: "Zorblat", ProviderIds: { Tmdb: "1.5" }, People: [{ Name: "A", Role: "", Type: "Actor" }, { Name: "B", Type: "GuestStar" }, { Name: "C", Type: "Actor" }] },
];
const SOURCES: Row[] = [
  { Id: id(1) }, { Id: id(1), Container: "", Size: 0, RunTimeTicks: 0, MediaStreams: [] }, { Id: id(1), Container: "MOV,mp4", Size: 5_000_000_000, RunTimeTicks: 12_345, Name: " Cut " }, { Id: id(1), Name: "x".repeat(79) + "é𝄞z" },
  ...["HDR10", "HDR10Plus", "HLG", "DOVI", "DOVIWithSDR", "SDR", "Unknown", null].map((VideoRangeType) => ({ Id: id(1), MediaStreams: [picture("HEVC", 100, 50, { VideoRangeType })] })),
  { Id: id(1), MediaStreams: [{ Type: "Video", Index: 0 }, picture("h264", 1, 1), { Type: "Audio", Index: 1 }, { Type: "Audio", Index: 2, Codec: "", Language: "", Title: "T", Channels: 0, IsForced: true }, { Type: "Subtitle", Index: 3, IsExternal: true }, { Type: "Subtitle", Index: 4, Codec: "PGSSUB", Title: "Signs", IsDefault: true }, { Type: "EmbeddedImage", Index: 5 }] },
];
const PATHS: [string, number, Trouble[]][] = [["none", 0, []], ["one page", 199, []], ["a full page", 200, []], ["three pages", 401, []], ["no total", 200, [{ when: "StartIndex=0&", json: { Items: [] } }]]];

const TABLES: Record<string, string> = {
  libraries: "id", local_items: "id", media_files: "id", content_meta: "id", content_genres: "contentId, id", content_countries: "contentId, id", content_themes: "contentId, id", people: "id", title_people: "titleKey, rowid",
};

async function main() {
  const { initDB, databasePath } = await import("../../../src/db");
  await initDB();
  const { loadSettings, saveSetting } = await import("../../../src/config/settings");
  await loadSettings();
  const scanner = await import("../../../src/content/library/scanner");
  const jf = await import("../../../src/content/library/jellyfin");
  const { clearXtreamMem } = await import("../../../src/services/xtreamCache");
  jf.setJellyfinTransport(jellyfin as any);
  await saveSetting("tmdbToken", "made-up");
  await saveSetting("imdbMatching", false);

  const sqlite3 = ((await import("sqlite3")) as any).default;
  const raw = await new Promise<any>((yes, no) => { const db = new sqlite3.Database(databasePath, (e: any) => (e ? no(e) : yes(db))); });
  raw.configure("busyTimeout", 5000);
  const q = (sql: string, args: any[] = []) => new Promise<Row[]>((yes, no) => raw.all(sql, args, (e: any, rows: Row[]) => (e ? no(e) : yes(rows))));
  await q("PRAGMA foreign_keys=OFF");

  const isTag = (t: string) => t.startsWith("content_") && t !== "content_meta";
  const dump = async () => {
    const out: Record<string, Row[]> = {};
    for (const [t, order] of Object.entries(TABLES)) {
      const rows = await q(`SELECT * FROM \`${t}\` ORDER BY ${order}`);
      out[t] = rows.map((r) => Object.fromEntries(Object.entries(r).filter(([k, v]) => v !== null && !(k === "id" && isTag(t)))));
    }
    return out;
  };

  const scenarios: any[] = [];
  let fresh: any = null;
  for (const s of SCENARIOS) {
    for (const t of [...Object.keys(TABLES), "xtream_cache", "sqlite_sequence"]) await q(`DELETE FROM \`${t}\``);
    clearXtreamMem();
    clock = START;
    for (const [t, rows] of Object.entries(s.before ?? {})) {
      for (const r of rows) await q(`INSERT INTO \`${t}\` (${Object.keys(r).join(", ")}) VALUES (${Object.keys(r).map(() => "?").join(", ")})`, Object.values(r));
    }
    let known = await dump();
    const recorded: any = { name: s.name, before: known, steps: [] };
    for (const step of s.steps) {
      clock += (step.after ?? 0) + 61_000;
      begun = clock;
      asks = []; questions = [];
      home = step.home ?? home;
      trouble = step.trouble ?? [];
      const said = await scanner.scanLibraries(step.only);
      const now = await dump();
      const after = Object.fromEntries(Object.entries(now).filter(([t, rows]) => JSON.stringify(rows) !== JSON.stringify(known[t])));
      const isKept = ([file, row]: [number, Row]) => Object.entries(row).every(([k, v]) => (now.media_files.find((f) => f.id === file)?.[k] ?? null) === v);
      if (step.keeps?.some(isKept)) throw new Error(`Node does the same: ${s.name}`);
      // Of a step Rust does otherwise only the questions count.
      recorded.steps.push({ name: step.name, now: begun, questions, asks, said, ...(step.only ? { only: step.only, libraries: home.libraries } : {}), ...(step.differs ? { differs: true, keeps: step.keeps } : { after }) });
      known = now;
    }
    if (s.before) recorded.begins = true; else fresh = recorded.steps.shift();
    scenarios.push(recorded);
  }

  const pure: any = {
    items: ITEMS.map((i) => [i, JSON.stringify(jf.nfoOf(i as any)), JSON.stringify(jf.artOf(i as any))]),
    sources: SOURCES.map((x) => {
      const f = jf.fileFieldsOf(x as any);
      return [x, { ...f, audioTracks: JSON.stringify(f.audioTracks), subtitleTracks: JSON.stringify(f.subtitleTracks), sidecars: JSON.stringify(f.sidecars) }, jf.versionLabelOf(x as any, 2), jf.versionLabelOf(x as any, 1)];
    }),
    stills: ["tag-5", "é", "|"].map((t) => [t, (jf.tagVersion(t) % 2_000_000) * 1000]),
    pages: [],
  };
  for (const [name, count, wrong] of PATHS) {
    questions = []; trouble = wrong;
    home = { libraries: [], items: { [FILMS]: { Movie: Array.from({ length: count }, (_, i) => ({ Id: id(i + 1) })) } } };
    const got = await jf.jellyfinItems(FILMS, "Movie");
    pure.pages.push([name, count, questions.map((x) => x.ask), got.length]);
  }

  const text = JSON.stringify({ films: FILMS, fresh, scenarios, pure }) + "\n";
  if ([folder, "pc-gen-", os.userInfo().username, KEY, "jellyfin.invalid"].some((own) => text.includes(own))) throw new Error("the key, the address or a path of this machine was recorded");
  const file = `${here}/jellyfin-sync.json`;
  fs.writeFileSync(file, text);
  console.log(`jellyfin-sync.json: ${fs.statSync(file).size} bytes`);
  for (const s of scenarios) for (const x of s.steps) console.log(`  ${s.name}, ${x.name}: ${x.questions.length} + ${x.asks.length} questions; ${x.said}; ${Object.keys(x.after ?? {}).join(" ")}`);
  await new Promise<void>((yes) => raw.close(() => yes()));
}

main().then(() => { try { fs.rmSync(folder, { recursive: true, force: true }); } catch { /* Windows holds the database */ } process.exit(0); }, (e) => { console.error(e); process.exit(1); });
