// Writes rust/tests/cases/title-store.json: what Node's own functions leave in the database when a
// title is stored, tagged, credited, hidden, shown and merged (metaEnrichment.ts upsertContent,
// enrichLocalTitle without an answer, storeDetails, hideTitle, recomputeRepresentatives, mergeTitles, unmergeTitle; tags.ts replaceTags;
// people.ts storePeople). Each scenario is a small database of invented titles, a list of steps with
// the time of each, and the tables that changed after each step. rust/crates/titles/src/title_store.rs and
// title_people.rs take the same steps and must leave the same rows.
// The clock stands still during a step, nothing is asked from outside.
// Run: node scripts/in-temp.mjs rust/tests/cases/gen-title-store.ts
//
// Privately, over a copy of a real database (the result never goes into the repository):
//   TITLE_STORE_COPY=<copy of database.db> TITLE_STORE_OUT=<file> node scripts/in-temp.mjs rust/tests/cases/gen-title-store.ts
// stores 2,000 of its titles again from the kept TMDB answers; the Rust test
// `a_private_recording_gives_the_same_rows` replays the file named by TITLE_STORE_PRIVATE.
import fs from "fs";
import Module from "module";
import os from "os";
import path from "path";

const COPY = process.env.TITLE_STORE_COPY;
const OUT = process.env.TITLE_STORE_OUT;
const folder = fs.mkdtempSync(path.join(os.tmpdir(), "pc-gen-title-store-"));
process.env.JWT_SECRET = "test-secret-for-the-title-store-cases-only-9876543210";
process.env.SQLITE_DB_PATH = folder;
const here = path.dirname(new URL(import.meta.url).pathname.replace(/^\/([A-Za-z]:)/, "$1"));

// ── a clock that stands still ───────────────────────────────────────────────────────────────
const RealDate = Date;
let clock = RealDate.UTC(2026, 11, 22, 10, 0, 0, 0);
class StoodDate extends RealDate {
  constructor(...args: any[]) {
    if (args.length) super(...(args as [any]));
    else super(clock);
  }
  static now() { return clock; }
}
globalThis.Date = StoodDate as DateConstructor;

// metaEnrichment.ts keeps upsertContent and resolveMeta to itself: they are handed out here, unchanged.
const proto = (Module as any).prototype;
const compile = proto._compile;
proto._compile = function (this: any, code: string, file: string, ...rest: any[]) {
  const mine = file.replace(/\\/g, "/").endsWith("src/content/metaEnrichment.ts");
  if (!mine) return compile.call(this, code, file, ...rest);
  // tsx wraps a module in a function: before its last line.
  const end = code.lastIndexOf("\n})()");
  if (end < 0) throw new Error("tsx no longer wraps modules this way");
  return compile.call(this, `${code.slice(0, end)}\n;globalThis.__titleStore = { upsertContent, resolveMeta };${code.slice(end)}`, file, ...rest);
};

type Row = Record<string, any>;
interface Step { do: string; [key: string]: any }
interface Scenario { name: string; tables?: Record<string, Row[]>; lists?: Record<string, any[]>; steps: Step[] }

const AT = "2026-12-01 08:00:00.000 +00:00";
const at = (day: number) => `2026-12-${String(day).padStart(2, "0")} 08:00:00.000 +00:00`;
const TMDB = "https://image.tmdb.org/t/p";
const DETAILS = { tagline: null, ageRating: null, runtime: null, studios: [], collection: null, originalTitle: null, premiered: null, logo: null, people: [] };
const person = (kind: string, name: string, tmdbPersonId: number | null, extra: Row = {}) => ({ kind, name, role: null, order: 0, tmdbPersonId, photo: null, gender: null, ...extra });
const NONE = {
  poster: null, backdrop: null, backdropHd: null, year: "", originalLanguage: null, tmdbId: null, source: "none", genres: [], countries: [], themes: [],
  cast: null, director: null, overview: null, rating: null, ratingCount: null, imdbId: null, trailerKey: null, details: null,
};
const matched = (tmdbId: number, extra: Row = {}) => ({
  ...NONE, tmdbId, source: "tmdb", year: "2019", originalLanguage: "en", poster: `${TMDB}/w500/p${tmdbId}.jpg`, backdrop: `${TMDB}/original/b${tmdbId}.jpg`,
  backdropHd: `${TMDB}/original/b${tmdbId}.jpg`, overview: `What happens in ${tmdbId}.`, genres: ["Drama"], countries: ["Canada"], details: { ...DETAILS }, ...extra,
});
const FULL = matched(500, {
  genres: ["Drama", "Action", "Drama", " Comedy "], countries: ["Canada", "India"], themes: ["Heist", "Revenge"], cast: "Ann Actor, Ben Player", director: "Dee Rector",
  rating: 7.4, ratingCount: 812, imdbId: "tt0000500", trailerKey: "trailer500",
  details: {
    tagline: "It's a \"glass\" world", ageRating: "PG-13", runtime: 121, studios: ["Studio One", "Studio Two"], collection: "The Glass Collection", originalTitle: "Verre",
    premiered: "2019-03-04", logo: `${TMDB}/original/l500.png`,
    people: [
      person("cast", "Ann Actor", 11, { role: "Lead", photo: `${TMDB}/w185/ann.jpg`, gender: 1 }),
      person("cast", "Ben Player", 12, { role: "Friend", order: 1, gender: 2 }),
      person("cast", "Ann Actor", 11, { role: "Lead", order: 2, gender: 1 }),
      person("cast", "Ann Actor", 11, { role: "Twin", order: 3, gender: 1 }),
      person("director", "Dee Rector", 13, { gender: 0 }),
      person("writer", "Wes Writer", 14, { role: "Screenplay" }),
      person("writer", "Wes Writer", 14, { role: "Story", order: 1 }),
      person("writer", "Will Words", 15, { role: "Novel", order: 2 }),
    ],
  },
});
const title = (id: string, extra: Row = {}): Row => ({
  id, type: id.startsWith("series") ? "series" : "movie", name: id, year: "2019", source: "none", enrichedAt: AT, portalCategoryId: "1", isRepresentative: 0, createdAt: AT, updatedAt: AT, ...extra,
});
const tag = (contentId: string, value: string, isRepresentative: number | null = null) => ({ contentId, value, isRepresentative });
const progress = (userId: number, mediaId: string, extra: Row = {}) => ({ userId, profileId: 1, mediaId, progress: 0.5, completed: 0, meta: "{\"position\":61}", createdAt: AT, updatedAt: AT, ...extra });
const saved = (userId: number, contentId: string) => ({ userId, profileId: 1, contentId, addedAt: 1 });
const store = (id: string, name: string, found: Row, category = "1"): Step => ({ do: "store", id, kind: id.startsWith("series") ? "series" : "movie", name, category, found });
/** A title stored from the provider's data while TMDB gives no answer. */
const open = (id: string, name: string, found: Row, category = "1"): Step => ({ ...store(id, name, found, category), do: "open" });
const LOCKED = JSON.stringify({ poster: "poster.png", backdrop: "@movie_9", logo: "logo.png", v: 5 });
const SLOT = 2 ** 48;

const SCENARIOS: Scenario[] = [
  {
    name: "one title over its life",
    tables: { user_progress: [progress(1, "movie_1"), progress(2, "movie_1", { completed: 1 })], user_list: [saved(1, "movie_1")] },
    steps: [
      store("movie_1", "Glass Orchard - HD", FULL),
      { do: "shown" },
      { do: "sql", sql: `UPDATE content_meta SET imdbRating = 8.1, imdbVotes = 1000, rtRating = '91%', metascore = 77, omdbCheckedAt = '${AT}', ratingsCheckedAt = '${AT}', backdropCheckedAt = '${AT}', providerAddedAt = 5` },
      store("movie_1", "Glass Orchard - HD", FULL),
      { do: "shown" },
      // The same match, less known about it: nothing that was there is blanked.
      store("movie_1", "Glass Orchard - HD", matched(500, { genres: ["Drama", "Action", "Comedy"], countries: ["Canada", "India"], themes: ["Heist", "Revenge"] })),
      store("movie_1", "Glass Orchard 4K", matched(500, { rating: 6, ratingCount: null, genres: ["Action", "Drama"], details: null })),
      // Another title: what only the old one had goes.
      store("movie_1", "Glass Orchard 4K", matched(501, { imdbId: "tt0000501", details: { ...DETAILS, runtime: 90.5, tagline: "", people: [person("cast", "Cat Cast", 21)] } })),
      { do: "shown" },
      store("movie_1", "Glass Orchard 4K", { ...NONE, year: "2019", source: "provider", genres: ["Uncategorized"], countries: ["India"], poster: "http://portal.invalid/p.jpg", overview: "The portal's plot." }, "7"),
      { do: "shown" },
      store("movie_1", "Glass Orchard 4K", NONE, "7"),
      store("movie_1", "Glass Orchard 4K", matched(500, { details: null }), "7"),
      { do: "shown" },
    ],
  },
  {
    name: "titles nobody matched",
    steps: [
      store("movie_2", "Harbor Lights (2011)", { ...NONE, year: "2011" }),
      store("movie_3", "O'Neill's \"Sky\" \\ 100% 日本 😀", { ...NONE, source: "provider", genres: ["Uncategorized"], overview: "It's\na plot" }, ""),
      store("series_4", "Lantern Bay S02", { ...NONE, year: "2020" }, "12"),
      store("series_5", "Lantern Bay : Season 3", { ...NONE, year: "2021" }, "12"),
      store("series_6", "Lantern Bay S01", { ...NONE, year: "2018" }, ""),
      store("series_7", "Lantern Bay S04", matched(700, { year: "2017" }), "12"),
      store("movie_8", "Zero", matched(0, { details: { ...DETAILS, people: [person("cast", "Own List", 31)] } })),
      store("movie_L9", "Harbor Lights", { ...NONE, year: "" }, "local"),
      { do: "shown" },
    ],
  },
  ...([
    ["the poster", { poster: "poster.png", v: 1 }], ["the backdrop", { backdrop: "backdrop.jpg", v: 1 }], ["the logo", { logo: "@movie_77", v: 1 }],
    ["everything", { poster: "a.png", backdrop: "b.png", logo: "c.png", v: 1 }], ["nothing (a version alone)", { v: 1 }], ["nothing (empty names)", { poster: "", backdrop: null, logo: 0 }],
    ["everything, as a text in JSON", LOCKED], ["nothing (a text that is no JSON)", "not json"], ["nothing (a list)", ["poster"]],
  ] as [string, any][]).map(([what, lock]): Scenario => ({
    name: `custom art locks ${what}`,
    tables: { content_meta: [title("movie_1", { name: "Glass Orchard", tmdbId: 499, source: "tmdb", poster: "local-art:cmovie_1:poster:1", backdrop: "local-art:cmovie_1:backdrop:1", backdropHd: null, logo: "local-art:cmovie_1:logo:1", tagline: "Old", artLocked: JSON.stringify(lock) })] },
    steps: [
      store("movie_1", "Glass Orchard", FULL),
      store("movie_1", "Glass Orchard", { ...NONE, year: "2019" }),
      { do: "details", id: "movie_1", details: { ...DETAILS, logo: `${TMDB}/original/new.png` } },
    ],
  })),
  {
    name: "TMDB gives no answer",
    tables: {
      content_meta: [
        title("movie_L1", { name: "Glass Orchard", tmdbId: 500, source: "tmdb", poster: "p", rating: 7, tagline: "Kept", logo: "l", portalCategoryId: "local", groupKey: "movie:glass orchard:tmdb500", isRepresentative: 1 }),
        title("movie_L6", { name: "Old Name", poster: "local-art:cmovie_L6:poster:1", backdrop: "b", overview: "o", artLocked: "{\"poster\":\"poster.png\"}", portalCategoryId: "local", groupKey: "movie:old name:2019", isRepresentative: 1 }),
      ],
      content_genres: [tag("movie_L1", "Drama", 1), tag("movie_L6", "Drama", 1)],
      system_config: [{ key: "kept_title:movie_5", value: "{\"artLocked\":{\"poster\":\"poster.png\",\"v\":3},\"tmdbIdLocked\":9,\"poster\":\"local-art:cmovie_5:poster:3\",\"backdrop\":null,\"backdropHd\":null,\"logo\":null}", createdAt: AT, updatedAt: AT }],
    },
    steps: [
      { ...open("movie_L1", "Glass Orchard", { ...NONE, year: "2019" }, "local"), library: true },
      { ...open("movie_L2", "Harbor Lights", { ...NONE, year: "2011" }, "local"), library: true },
      // One nobody matched has nothing to lose: it takes its new name. The picture the admin chose stays.
      { ...open("movie_L2", "Harbor Light", { ...NONE, year: "2012" }, "local"), library: true },
      { ...open("movie_L6", "New Name", { ...NONE, year: "2020" }, "local"), library: true },
      open("movie_3", "Harbor Lights - HD", { ...NONE, year: "2011", source: "provider", genres: ["Uncategorized"], poster: "http://portal.invalid/p.jpg", overview: "The portal's plot." }),
      open("movie_5", "Copper Moon", { ...NONE, year: "2001", poster: "http://portal.invalid/p.jpg" }),
      store("movie_3", "Harbor Lights - HD", matched(503)),
      { do: "shown" },
    ],
  },
  {
    name: "the admin's work outlives a hidden title",
    tables: {
      content_meta: [
        title("movie_1", { name: "Glass Orchard", tmdbId: 500, tmdbIdLocked: 500, source: "tmdb", groupKey: "movie:k", isRepresentative: 1, poster: "local-art:cmovie_1:poster:3", backdrop: "b", backdropHd: "h", logo: "local-art:cmovie_1:logo:3", artLocked: "{\"poster\":\"poster.png\",\"logo\":\"é \\\"logo\\\".png\",\"v\":3}" }),
        title("movie_2", { name: "Pinned", tmdbIdLocked: 7, poster: "" }), title("movie_3", { name: "Version alone", poster: "p", artLocked: "{\"v\":3}" }), title("movie_4", { name: "Nothing", poster: "p" }),
        title("movie_5", { name: "Text", backdrop: "b5", backdropHd: "h5", artLocked: LOCKED }), title("movie_6", { name: "Long", poster: "x".repeat(1200), artLocked: JSON.stringify({ poster: "y".repeat(1001), v: 1 }) }),
        title("movie_7", { name: "Too long", poster: "x".repeat(1200), backdrop: "x".repeat(1200), logo: "x".repeat(1200), artLocked: JSON.stringify({ poster: "y".repeat(1200) }) }),
        title("movie_8", { name: "Pinned text", tmdbIdLocked: 8, artLocked: "\"no json\"" }), title("movie_9", { name: "Pinned list", tmdbIdLocked: 9, artLocked: "[\"poster\",2]" }),
        title("series_1", { name: "Lantern Bay", artLocked: "{\"backdrop\":\"b.png\"}", backdrop: "local-art:cseries_1:backdrop:1" }),
      ],
      user_progress: [progress(1, "movie_1")],
    },
    steps: [
      ...["movie_1", "movie_2", "movie_3", "movie_4", "movie_5", "movie_6", "movie_7", "movie_8", "movie_9", "series_1"].map((id) => ({ do: "hide", id, slot: 0 })),
      { do: "hide", id: "movie_1", category: "1", slot: 0 },
      store("movie_1", "Glass Orchard", FULL),
      store("movie_2", "Pinned", { ...NONE, year: "2019" }),
      store("movie_4", "Nothing", matched(504)),
      store("movie_5", "Text", matched(505)),
      open("movie_6", "Long", { ...NONE, year: "2019" }),
      store("movie_7", "Too long", matched(507)),
      store("movie_8", "Pinned text", matched(508)),
      store("movie_9", "Pinned list", matched(509)),
      store("series_1", "Lantern Bay", { ...NONE, year: "2019" }),
      store("movie_1", "Glass Orchard", matched(501)),
      { do: "hide", id: "movie_1", slot: 0 },
      { do: "shown" },
    ],
  },
  {
    name: "a match chosen by hand",
    steps: [
      store("movie_1", "Glass Orchard", FULL),
      { ...store("movie_1", "Glass Orchard", matched(900)), do: "hand", pin: 900 },
      // Late answers of a pass that asked before.
      store("movie_1", "Glass Orchard", FULL),
      store("movie_1", "Glass Orchard", NONE),
      store("movie_1", "Glass Orchard - HD", matched(900)),
      { ...store("movie_1", "Glass Orchard", matched(901)), do: "hand", pin: 901 },
      { ...store("movie_1", "Glass Orchard", NONE), do: "hand", pin: null },
      store("movie_1", "Glass Orchard", FULL),
      { do: "shown" },
    ],
  },
  {
    name: "details alone",
    tables: {
      content_meta: [
        title("movie_1", { tmdbId: 500, tagline: "Kept", runtime: 90, studios: "Kept Studio", writers: "Kept Writer" }), title("series_2", { tmdbId: 500 }), title("movie_3"), title("movie_4", { tmdbId: 500 }),
      ],
    },
    steps: [
      { do: "details", id: "movie_1", details: DETAILS },
      { do: "details", id: "movie_1", details: { ...FULL.details, runtime: 45.25, people: Array.from({ length: 9 }, (_, i) => person("writer", `Writer ${i % 8}`, 40 + (i % 8), { role: i > 7 ? "Story" : "Writer", order: i })) } },
      { do: "details", id: "series_2", details: { ...FULL.details, logo: null } },
      { do: "details", id: "movie_3", details: FULL.details },
      { do: "details", id: "movie_4", details: { ...DETAILS, people: [person("cast", "Only One", 60)] } },
      { do: "details", id: "movie_none", details: FULL.details },
    ],
  },
  {
    name: "tags",
    tables: { content_meta: [title("movie_1", { isRepresentative: 1 }), title("movie_2")], content_genres: [tag("movie_1", "Drama", 1), tag("movie_1", "Action", 1), tag("movie_2", "Drama", 0)] },
    steps: [
      { do: "tags", table: "content_genres", id: "movie_1", values: ["Drama", " Action", "Drama", "", "  "], shown: null },
      { do: "tags", table: "content_genres", id: "movie_1", values: ["Drama", "Action"], shown: false },
      { do: "tags", table: "content_genres", id: "movie_1", values: ["Drama", "Action"], shown: true },
      { do: "tags", table: "content_genres", id: "movie_1", values: ["Action", "Drama"], shown: true },
      { do: "tags", table: "content_genres", id: "movie_1", values: ["action", "Action", " Sci-Fi﻿", "Crime & 'Punishment'"], shown: null },
      { do: "tags", table: "content_genres", id: "movie_1", values: [], shown: null },
      { do: "tags", table: "content_countries", id: "movie_2", values: ["Canada", "Türkiye"], shown: false },
      { do: "tags", table: "content_themes", id: "movie_2", values: ["Heist"], shown: null },
      { do: "shown" },
    ],
  },
  {
    name: "cast and crew",
    tables: {
      people: [
        { id: 1, tmdbPersonId: 101, name: "Unique Known", photo: "/u.jpg", gender: null },
        { id: 2, tmdbPersonId: 102, name: "Shared Name", photo: null, gender: 0 },
        { id: 3, tmdbPersonId: 103, name: "Shared Name", photo: null, gender: 2 },
        { id: 7, tmdbPersonId: null, name: "Only Aname", photo: null, gender: null },
        { id: 8, tmdbPersonId: 104, name: "Mono", photo: null, gender: null, biography: "Kept" },
      ],
    },
    steps: [
      {
        do: "people", key: "movie:900",
        people: [
          person("cast", "Unique Known", null, { role: "A", photo: "http://nfo.invalid/u.jpg" }), person("cast", "Shared Name", null, { role: "B", order: 1 }), person("cast", "Only Aname", null, { role: "C", order: 2, photo: `${TMDB}/w185/only.jpg` }),
          person("cast", "Mono", null, { order: 3 }), person("cast", "New Namesake", null, { order: 4, photo: `${TMDB}/w185/new.jpg`, gender: 2 }), person("director", "New Namesake", null), person("cast", "New Namesake", null, { order: 5 }),
          person("cast", " Unique Known ", null, { order: 6 }), person("cast", "Zero Id", 0, { order: 7, gender: 1 }),
        ],
      },
      {
        do: "people", key: "movie:900",
        people: [
          person("cast", "Unique Renamed", 101, { gender: 0 }), person("cast", "Shared Name", 102, { order: 1, gender: 1, photo: `${TMDB}/w185/s.jpg` }), person("cast", "Shared Name", 103, { order: 2, gender: 0, photo: "" }),
          person("cast", "First Spelling", 105, { order: 3 }), person("writer", "Second Spelling", 105, { role: "Story" }), person("writer", "Second Spelling", 105, { role: "Story", order: 9 }), person("creator", "It's O'Hara", 106, { role: "" }), person("creator", "It's O'Hara", 106),
        ],
      },
      {
        do: "people", key: "movie:900",
        people: [person("cast", "Unique Renamed", 101, { gender: 0 }), person("cast", "Shared Name", 102, { order: 1, gender: 1, photo: `${TMDB}/w185/s.jpg` })],
      },
      { do: "people", key: "movie:901", people: [person("cast", "Unique Renamed", 101, { gender: 3 }), person("cast", "Unique Renamed", null, { order: 1 })] },
      { do: "people", key: "movie:900", people: [] },
      { do: "people", key: "series:900", people: [] },
    ],
  },
  {
    name: "two copies of one film, the shown one hidden and back",
    tables: {
      user_progress: [progress(1, "movie_1"), progress(2, "movie_1", { completed: 1 }), progress(1, "movie_2"), progress(1, "series_1")],
      user_list: [saved(1, "movie_1"), saved(2, "movie_2"), saved(2, "movie_1")],
      system_config: [{ key: "other", value: "{\"a\":1}", createdAt: AT, updatedAt: AT }],
    },
    lists: { vod_streams_1: [{ stream_id: "1", name: "a" }, { stream_id: 2, name: "b" }, { stream_id: "11", name: "c" }], vod_streams_5: [{ stream_id: 1, name: "a" }], "vod_streams_*": [{ stream_id: "3" }], series_list_1: [{ series_id: "1" }, { series_id: 9 }] },
    steps: [
      store("movie_1", "Glass Orchard", FULL),
      store("movie_2", "Glass Orchard - Hindi", FULL),
      { do: "shown" },
      { do: "hide", id: "movie_2", category: "5", slot: 0 },
      { do: "shown" },
      store("movie_2", "Glass Orchard - Hindi", FULL),
      { do: "shown" },
      { do: "hide", id: "movie_1", category: "5", slot: 0 },
      // Hidden again while it is not there: noted once, the first time.
      { do: "hide", id: "movie_1", category: "1", slot: 0 },
      store("movie_1", "Glass Orchard", FULL),
      { do: "shown" },
      { do: "hide", id: "series_1", category: "1", slot: 0 },
      { do: "hide", id: "series_9", category: "1", slot: 0 },
      { do: "hide", id: "movie_3", category: "*", slot: 0 },
      { do: "hide", id: "movie_404", slot: 0 },
      { do: "hide", id: "movie_2", slot: 0 },
      { do: "hide", id: "movie_1", category: "", slot: 0 },
    ],
  },
  {
    name: "another profile's titles are not hidden",
    tables: { content_meta: [title("movie_1", { isRepresentative: 1 }), title(`movie_${SLOT + 1}`, { isRepresentative: 1 }), title("movie_0"), title("series_12:3"), title("movie_L4", { portalCategoryId: "local" })], user_progress: [progress(1, "movie_1"), progress(1, `movie_${SLOT + 1}`)] },
    steps: [
      { do: "hide", id: "movie_1", category: "1", slot: 1 },
      { do: "hide", id: `movie_${SLOT + 1}`, category: "1", slot: 0 },
      { do: "hide", id: "movie_0", category: "1", slot: 1 },
      { do: "hide", id: "series_12:3", category: "1", slot: 2 },
      { do: "hide", id: "movie_L4", category: "1", slot: 1 },
      { do: "hide", id: `movie_${SLOT + 1}`, category: "*", slot: 1 },
      { do: "hide", id: "movie_1", slot: 0 },
    ],
  },
  {
    name: "which copy takes over",
    tables: {
      content_meta: [
        title("movie_1", { groupKey: "movie:a:", isRepresentative: 1 }), title("movie_2", { groupKey: "movie:a:", poster: "p", enrichedAt: at(3) }), title("movie_3", { groupKey: "movie:a:", source: "tmdb", enrichedAt: at(2) }), title("movie_4", { groupKey: "movie:a:", source: "tmdb", poster: "", enrichedAt: at(4) }),
        title("movie_5", { groupKey: "movie:a:", source: "tmdb", enrichedAt: at(4) }), title("movie_10", { groupKey: "movie:b:", isRepresentative: 1 }), title("movie_11", { groupKey: "movie:b:", enrichedAt: null }), title("movie_12", { groupKey: "movie:b:", enrichedAt: null, isRepresentative: null }),
        title("movie_20", { groupKey: "movie:c:", isRepresentative: 1 }), title("movie_30", { groupKey: null, isRepresentative: 1 }), title("movie_40", { groupKey: "movie:d:", isRepresentative: 0 }), title("movie_41", { groupKey: "movie:d:", isRepresentative: 1 }),
        title("movie_50", { groupKey: "movie:e:", isRepresentative: 1 }), title("movie_51", { groupKey: "movie:e:", poster: "p", enrichedAt: at(9) }), title("movie_L52", { groupKey: "movie:e:", portalCategoryId: "local" }), title("movie_53", { groupKey: "movie:e:", source: "tmdb", enrichedAt: null }),
        title("movie_61", { groupKey: "movie:f:" }), title("movie_60", { groupKey: "movie:f:" }), title("movie_62", { groupKey: "movie:f:", isRepresentative: 1 }),
      ],
      content_genres: [tag("movie_1", "Drama", 1), tag("movie_2", "Drama", 0), tag("movie_5", "Drama", null), tag("movie_5", "Action", 0), tag("movie_12", "Drama", 0)],
      content_countries: [tag("movie_5", "India", 0)], content_themes: [tag("movie_5", "Heist", 0), tag("movie_41", "Heist", 1)],
    },
    steps: ["movie_1", "movie_5", "movie_10", "movie_20", "movie_30", "movie_40", "movie_50", "movie_53", "movie_L52", "movie_62"].map((id) => ({ do: "hide", id, slot: 0 })),
  },
  {
    name: "one shown title in each group",
    tables: {
      content_meta: [
        title("movie_1", { groupKey: "movie:a:", source: "tmdb", isRepresentative: 1 }), title("movie_2", { groupKey: "movie:a:", source: "tmdb", portalCategoryId: "local", isRepresentative: 1 }), title("movie_3", { groupKey: "movie:a:", source: "provider", poster: "p" }),
        title("movie_4", { groupKey: "movie:b:", poster: "" }), title("movie_5", { groupKey: "movie:b:", enrichedAt: at(9) }), title("movie_6", { groupKey: null, isRepresentative: 1 }), title("movie_7", { groupKey: "movie:c:", isRepresentative: null }), title("movie_70", { groupKey: "movie:c:", isRepresentative: null }),
        title("movie_8", { groupKey: "movie:d:", source: null, portalCategoryId: null, enrichedAt: null }), title("movie_9", { groupKey: "movie:d:", source: "none", portalCategoryId: null, enrichedAt: at(1) }), title("movie_10", { groupKey: "", isRepresentative: 0 }), title("movie_11", { groupKey: "movie:e:", isRepresentative: 1 }),
      ],
      content_genres: ["movie_1", "movie_2", "movie_4", "movie_5", "movie_6", "movie_7", "movie_9"].map((id, i) => tag(id, "Drama", [null, 0, 1][i % 3])),
      content_countries: [tag("movie_2", "India", 1), tag("movie_1", "India", 1)], content_themes: [tag("movie_11", "Heist", 0), tag("movie_6", "Heist", null)],
    },
    steps: [{ do: "shown" }, { do: "shown" }, { do: "sql", sql: "UPDATE content_meta SET poster = 'p', isRepresentative = NULL WHERE id = 'movie_5'" }, { do: "shown" }],
  },
  {
    name: "titles merged by the admin",
    tables: {
      user_progress: ["movie_1", "movie_2", "movie_L3", "series_9"].map((id) => progress(1, id)), user_list: ["movie_1", "movie_L3", "movie_4"].map((id) => saved(1, id)),
    },
    steps: [
      store("movie_1", "Copper Moon - HD", matched(800, { genres: ["Drama"] })),
      store("movie_2", "Copper Moon UHD", matched(800, { genres: ["Drama"] })),
      store("movie_L3", "Copper Moon: Part \"One\" é", matched(800, { genres: ["Crime"], poster: null }), "local"),
      store("movie_4", "Copper Moon Rising", { ...NONE, year: "2020", genres: ["Uncategorized"] }),
      store("movie_5", "Willow", { ...NONE, year: "1999" }),
      store("series_9", "Copper Moon", matched(801)),
      { do: "sql", sql: "UPDATE content_meta SET trimmedName = NULL WHERE id = 'movie_5'" },
      { do: "shown" },
      { do: "merge", from: "movie_L3", into: "series_9" },
      { do: "merge", from: "movie_L3", into: "movie_L3" },
      { do: "merge", from: "movie_2", into: "movie_1" },
      { do: "merge", from: "movie_none", into: "movie_1" },
      { do: "merge", from: "movie_1", into: "movie_none" },
      { do: "merge", from: "movie_L3", into: "movie_1" },
      { do: "merge", from: "movie_1", into: "movie_L3" },
      // A chain: Copper Moon (with Part One) into Rising, Rising into Willow.
      { do: "merge", from: "movie_1", into: "movie_4" },
      { do: "merge", from: "movie_4", into: "movie_5" },
      // A new copy of a merged title follows.
      store("movie_6", "Copper Moon 4K", matched(800)),
      { do: "shown" },
      { do: "hide", id: "movie_L3", category: "local", slot: 0 },
      store("movie_L3", "Copper Moon: Part \"One\" é", matched(800, { genres: ["Crime"], poster: null }), "local"),
      { do: "shown" },
      { do: "unmerge", from: "movie:nothing:" },
      { do: "unmerge", from: "movie:copper moon:tmdb800" },
      { do: "unmerge", from: "movie:copper moon rising:2020" },
      { do: "unmerge", from: "movie:copper moon part \"one\" é:tmdb800" },
      { do: "unmerge", from: "movie:copper moon part \"one\" é:tmdb800" },
    ],
  },
  {
    name: "a merge kept from before, and one replaced",
    tables: {
      content_meta: [
        title("movie_1", { name: "Alpha Tide", groupKey: "movie:alpha tide:2019", trimmedName: "Alpha Tide", isRepresentative: 1 }), title("movie_2", { name: "Beta Tide", groupKey: null, trimmedName: "", isRepresentative: 0 }),
        title("movie_3", { name: "Gamma Tide", groupKey: "movie:gamma tide:2019", isRepresentative: 1 }), title("movie_4", { name: "Alpha Tide", groupKey: "movie:old key:", isRepresentative: 1 }),
      ],
      system_config: [{ key: "title_merges", value: JSON.stringify([{ type: "movie", from: "movie:delta:", to: "movie:epsilon:", fromName: "Delta", toName: "Ep's", at: "2026-11-05T10:00:00.000Z" }, { type: "movie", from: "movie:beta tide:2019", to: "movie:zeta:", fromName: "Beta", toName: "Zeta", at: "2026-11-06T10:00:00.000Z" }]), createdAt: AT, updatedAt: AT }],
    },
    steps: [{ do: "shown" }, { do: "merge", from: "movie_2", into: "movie_1" }, { do: "merge", from: "movie_4", into: "movie_3" }, { do: "unmerge", from: "movie:beta tide:2019" }, { do: "unmerge", from: "movie:delta:" }],
  },
];

const TABLES: Record<string, string> = {
  content_meta: "id", content_genres: "id", content_countries: "id", content_themes: "id", people: "id", title_people: "rowid", system_config: "key", user_progress: "userId, mediaId", user_list: "userId, contentId",
};

/** Tables of which a step records only the rows that changed or went, by this column. */
const BY_KEY: Record<string, string> = { content_meta: "id", people: "id", system_config: "key" };

async function main() {
  if (COPY) fs.copyFileSync(COPY, path.join(folder, "database.db"));
  const axios = (await import("axios")).default as any;
  axios.get = async (url: string) => { throw new Error(`asked outside: ${url}`); };
  const { initDB, databasePath } = await import("../../../src/db");
  await initDB();
  const me = await import("../../../src/content/metaEnrichment");
  const { upsertContent, resolveMeta } = (globalThis as any).__titleStore;
  const { replaceTags } = await import("../../../src/content/tags");
  const { storePeople } = await import("../../../src/content/people");
  const { loadTitleMerges } = await import("../../../src/content/titleMerges");
  const { setActiveSlot } = await import("../../../src/config/profileSlots");
  const { xtreamCache } = await import("../../../src/services/xtreamCache");
  const { ContentMeta } = await import("../../../src/models/ContentMeta");
  const models: Record<string, any> = {
    content_genres: (await import("../../../src/models/ContentGenre")).ContentGenre,
    content_countries: (await import("../../../src/models/ContentCountry")).ContentCountry,
    content_themes: (await import("../../../src/models/ContentTheme")).ContentTheme,
  };

  // Rows as SQLite holds them: Sequelize would turn dates and JSON into values.
  const sqlite3 = ((await import("sqlite3")) as any).default;
  const raw = await new Promise<any>((done, fail) => { const db = new sqlite3.Database(databasePath, (e: any) => (e ? fail(e) : done(db))); });
  raw.configure("busyTimeout", 5000);
  const q = (sql: string, args: any[] = []) => new Promise<Row[]>((done, fail) => raw.all(sql, args, (e: any, rows: Row[]) => (e ? fail(e) : done(rows))));
  await q("PRAGMA foreign_keys=OFF");
  const insert = (table: string, row: Row) => q(`INSERT INTO \`${table}\` (${Object.keys(row).map((c) => `\`${c}\``).join(", ")}) VALUES (${Object.keys(row).map(() => "?").join(", ")})`, Object.values(row));
  const full = async (sql: string): Promise<Row[]> => (await q(sql)).map((r) => Object.fromEntries(Object.entries(r).filter(([, v]) => v !== null)));
  const dump = async () => {
    const out: Record<string, Row[]> = {};
    for (const [t, order] of Object.entries(TABLES)) out[t] = await full(`SELECT * FROM \`${t}\` ORDER BY ${order}`);
    return out;
  };

  async function take(step: Step): Promise<any> {
    switch (step.do) {
      case "store": await upsertContent(step.id, step.kind, step.name, { ...step.found, tmdbId: step.found.tmdbId ?? undefined }, step.category, Date.now()); return undefined;
      case "hand": // applyMatch
        await upsertContent(step.id, step.kind, step.name, { ...step.found, tmdbId: step.found.tmdbId ?? undefined }, step.category, Date.now(), true);
        await ContentMeta.update({ tmdbIdLocked: step.pin }, { where: { id: step.id } });
        return undefined;
      case "open":
        if (!step.library) await upsertContent(step.id, step.kind, step.name, { ...step.found, tmdbId: undefined, unanswered: true }, step.category, Date.now());
        // As the library asks: without a TMDB key there is no answer. A matched title is refused.
        else await me.enrichLocalTitle({ contentId: step.id, type: step.kind, name: step.name, year: step.found.year || null }).catch((e: any) => { if (!/does not answer/.test(e.message)) throw e; });
        return undefined;
      case "details": await me.storeDetails(step.id, step.details); return undefined;
      case "tags": await replaceTags(models[step.table], step.id, step.values, step.shown === null ? {} : { isRepresentative: step.shown }); return undefined;
      case "people": await storePeople(step.key, step.people); return undefined;
      case "hide": setActiveSlot(step.slot); await me.hideTitle(step.id, step.category); return undefined;
      case "shown": await me.recomputeRepresentatives(); return undefined;
      case "merge":
        try { return await me.mergeTitles(step.from, step.into); } catch (e: any) { if (!(e instanceof me.MergeRefused)) throw e; return { refused: e.message }; }
      case "unmerge": return await me.unmergeTitle(step.from);
      case "sql": await q(step.sql); return undefined;
      default: throw new Error(step.do);
    }
  }

  if (COPY) {
    if (!OUT || path.resolve(OUT).startsWith(path.resolve(here, "../../.."))) throw new Error("TITLE_STORE_OUT names a file outside the repository");
    await loadTitleMerges();
    const every = await q("SELECT id, type, name, year, poster, overview, portalCategoryId, groupKey FROM content_meta WHERE enrichedAt IS NOT NULL ORDER BY id");
    const some = every.filter((_, i) => i % Math.max(1, Math.floor(every.length / 2000)) === 0).slice(0, 2000);
    const steps: Step[] = [];
    for (const r of some) {
      const key = `tmdb_${r.type === "movie" ? "movie" : "tv"}_${String(r.id).replace(/^(movie|series)_/, "")}`;
      if (!(await xtreamCache.get(key))) continue;
      const found = await resolveMeta(r.type === "movie" ? "movie" : "tv", key, r.name, r.year || "", [], [], r.poster, r.overview).catch(() => null);
      if (found && !found.unanswered) steps.push({ ...store(r.id, r.name, { ...found, tmdbId: found.tmdbId ?? null }, r.portalCategoryId || ""), kind: r.type });
    }
    await me.recomputeRepresentatives();
    // Only what the stored titles touch: their groups, tags, people of theirs and of those names.
    await q("CREATE TEMP TABLE mine (id TEXT PRIMARY KEY)");
    for (const s of steps) await q("INSERT OR IGNORE INTO mine SELECT id FROM content_meta WHERE id = ? OR groupKey = (SELECT groupKey FROM content_meta WHERE id = ?)", [s.id, s.id]);
    const keys = "SELECT id FROM mine UNION SELECT type || ':' || tmdbId FROM content_meta WHERE id IN mine";
    const parts: Record<string, string> = {
      content_meta: "id IN mine", content_genres: "contentId IN mine", content_countries: "contentId IN mine", content_themes: "contentId IN mine",
      people: "1", title_people: `titleKey IN (${keys})`, system_config: "key = 'title_merges'",
    };
    const part = async () => {
      const out: Record<string, Row[]> = {};
      for (const [t, where] of Object.entries(parts)) out[t] = await full(`SELECT * FROM \`${t}\` WHERE ${where} ORDER BY ${TABLES[t]}`);
      return out;
    };
    const before = await part();
    for (const s of steps) { clock += 1000; s.now = clock; await take(s); }
    clock += 1000;
    const last: Step = { do: "shown", now: clock };
    await take(last);
    steps.push({ ...last, after: await part() });
    fs.writeFileSync(OUT, JSON.stringify({ scenarios: [{ name: "a copy", before, lists: {}, steps }] }));
    console.log(`${steps.length - 1} titles stored again, ${fs.statSync(OUT).size} bytes`);
    return;
  }

  const scenarios: any[] = [];
  for (const s of SCENARIOS) {
    for (const t of [...Object.keys(TABLES), "xtream_cache", "sqlite_sequence"]) await q(`DELETE FROM \`${t}\``);
    xtreamCache.clearMemory?.();
    for (const [t, rows] of Object.entries(s.tables ?? {})) for (const r of rows) await insert(t, r);
    await loadTitleMerges();
    for (const [key, list] of Object.entries(s.lists ?? {})) await xtreamCache.set(key, list);
    const lists = async () => Object.fromEntries(await Promise.all(Object.keys(s.lists ?? {}).map(async (k) => [k, await xtreamCache.get(k)])));
    let known = await dump();
    const recorded: any = { name: s.name, before: known, lists: await lists(), steps: [] };
    for (const step of s.steps) {
      clock += 61_007;
      const answer = await take(step);
      const now = await dump();
      const after: Record<string, any> = {};
      for (const [t, rows] of Object.entries(now)) {
        if (JSON.stringify(rows) === JSON.stringify(known[t])) continue;
        const by = BY_KEY[t];
        const old = new Map(known[t].map((x) => [x[by], JSON.stringify(x)]));
        after[t] = !by ? rows : { set: rows.filter((x) => old.get(x[by]) !== JSON.stringify(x)), gone: [...old.keys()].filter((k) => !rows.some((x) => x[by] === k)) };
      }
      recorded.steps.push({ ...step, now: clock, ...(answer !== undefined ? { answer } : {}), after, ...(step.do === "hide" && s.lists ? { lists: await lists() } : {}) });
      known = now;
    }
    // Nothing a viewer has is ever touched.
    for (const t of ["user_progress", "user_list"]) if (recorded.steps.some((x: any) => t in x.after)) throw new Error(`${s.name}: ${t} changed`);
    scenarios.push(recorded);
  }
  const file = path.join(here, "title-store.json");
  fs.writeFileSync(file, JSON.stringify({ scenarios }) + "\n");
  console.log(`title-store.json: ${scenarios.length} scenarios, ${scenarios.reduce((n, s) => n + s.steps.length, 0)} steps, ${fs.statSync(file).size} bytes`);
}

main().then(() => process.exit(0), (e) => { console.error(e); process.exit(1); });
