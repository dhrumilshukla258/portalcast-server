// Writes rust/tests/cases/cards.json: Discover's cards and versions picker as Node's own routes
// make them (src/routes/discover/index.ts toMediaItem / cardsOf behind GET /api/user/list, and
// GET /api/v2/discover/variants), read from the database (the catalogSnapshot setting is off),
// plus what titleClean.ts and seasonParts.ts answer for ~350 names (channelOf, languageOfCategory,
// audioLanguageOf, languageCodeOfName). The tables Rust reads are dumped once; each request is
// recorded with the settings it ran under. Channel logos are Node state: the pre-origin values
// the answer stamp carries (channels.ts channelStampState) are recorded with them.
// rust/crates/catalog/src/cards.rs and title_clean.rs must give the same bytes, or leave it to Node (want null).
// Run: node scripts/in-temp.mjs rust/tests/cases/gen-cards.ts
import fs from "fs";
import os from "os";
import path from "path";

const SECRET = "test-secret-for-the-cards-parity-cases-only-9876543210";
process.env.JWT_SECRET = SECRET;
process.env.SQLITE_DB_PATH = fs.mkdtempSync(path.join(os.tmpdir(), "pc-gen-cards-"));
const here = path.dirname(new URL(import.meta.url).pathname.replace(/^\/([A-Za-z]:)/, "$1"));

const AT = "2026-12-22 10:00:00.000 +00:00";
const TMDB = "https://image.tmdb.org/t/p";
const HOST = { host: "tv.example.invalid:3000" };
const OTHER = { ...HOST, "x-forwarded-proto": "https", "x-forwarded-host": "play.example.invalid" };

type Meta = Record<string, string | number | null>;
const COLS = ["id", "type", "name", "trimmedName", "year", "poster", "backdrop", "backdropHd", "portalCategoryId", "cast", "director", "overview", "tagline", "ageRating", "runtime", "studios", "collection", "writers", "premiered", "logo", "tmdbId", "rating", "ratingCount", "imdbId", "imdbRating", "imdbVotes", "rtRating", "metascore", "groupKey", "isRepresentative", "originalLanguage"];

// ---- the titles the cards are made from ------------------------------------------------------
const CARDS: Meta[] = [
  { id: "movie_1", name: "Alpha HD", trimmedName: "Alpha", year: "2016", poster: `${TMDB}/w500/abcd1234.jpg`, backdrop: `${TMDB}/original/back5678.jpg`, backdropHd: `${TMDB}/w1280/hd999999.jpg`, portalCategoryId: "10", cast: "A, B", director: "D1", overview: "Overview one", tagline: "A \"quoted\" line\nwith café \\ and <b>", ageRating: "PG-13", runtime: 120, studios: "Studio A, Studio B", collection: "Saga", writers: "W One, W Two", premiered: "2016-01-02", logo: `${TMDB}/w500/logo1234.png`, tmdbId: 100, rating: 6.75, ratingCount: 40, imdbId: "tt001", imdbRating: 7.25, imdbVotes: 150, rtRating: "91%", metascore: 70, groupKey: "movie:g1", isRepresentative: 1 },
  { id: "movie_2", name: "Zee5 : Manemagalu 2016", trimmedName: "Zee5 : Manemagalu", year: "2016", poster: "http://portal.invalid/p2.jpg", imdbRating: 8, imdbVotes: 20 },
  { id: "movie_3", name: "HUM TV : Mere Humsafar", trimmedName: "Mere Humsafar", year: "2022", poster: "/stalker_portal/misc/logos/3.png", tmdbId: 5, rating: 8.05, ratingCount: 5 },
  { id: "movie_4", name: "Colors : Bigg Boss", trimmedName: null, year: "2020", poster: "", tmdbId: 9, rating: 7.25, ratingCount: 4 },
  { id: "movie_5", name: "Dangal - Telugu", trimmedName: "Dangal", year: "2016" },
  { id: "movie_6", name: "Blade Runner 2049", trimmedName: "Blade Runner 2049", year: "2017", rating: 9.95, imdbRating: 9.5, imdbVotes: 19 },
  { id: "movie_7", name: "Blade Runner 2049", trimmedName: "Blade Runner 2049", year: "2049" },
  { id: "movie_8", name: "Raw Name HD", trimmedName: null, year: null },
  { id: "movie_9", name: "Raw Name 2", trimmedName: "", year: "", cast: "", director: "", overview: "", tagline: "", ageRating: "", runtime: 0, studios: "", collection: "", writers: "", premiered: "", logo: "", imdbId: "", rtRating: "", metascore: 0, backdrop: "", backdropHd: "" },
  { id: "movie_10", name: "Kim's Convenience (2016)", trimmedName: "Kim's Convenience (2016)", year: "2016" },
  { id: "movie_11", name: "Show Name [2016]", trimmedName: "Show Name [2016]", year: "2016" },
  { id: "movie_12", name: "Name - 2016", trimmedName: "Name - 2016", year: "2016" },
  { id: "movie_13", name: "Name_2016", trimmedName: "Name_2016", year: "2016" },
  { id: "movie_14", name: "Spaced 2016  ", trimmedName: "Spaced 2016  ", year: " 2016 " },
  { id: "movie_15", name: "Odd year 2016", trimmedName: "Odd year 2016", year: "abcd" },
  { id: "movie_16", name: "2016", trimmedName: "2016", year: "2016" },
  { id: "movie_17", name: "Zee5 : HD", trimmedName: "Zee Hindi", year: "2015" },
  { id: "movie_18", name: "Star Plus | Anupama 2020", trimmedName: "Anupama 2020", year: "2020", tmdbId: 18, rating: 7, ratingCount: 1000, imdbRating: 0, imdbVotes: 500 },
  { id: "movie_19", name: "Asianet : Mylanchi", trimmedName: "Mylanchi", year: "2021", tmdbId: 0, rating: 0.05 },
  { id: "movie_20", name: "Aha : Telugu Indian Idol", trimmedName: "Telugu Indian Idol", year: "2022", imdbRating: 10, imdbVotes: 1000, rating: 8 },
  { id: "movie_21", name: "Plain", year: "2019", tmdbId: 7, rating: 7, ratingCount: null },
  { id: "movie_22", name: "TVmaze style", year: "2001", tmdbId: null, rating: 8.15 },
  { id: "movie_23", name: "Unrated", year: "2001", tmdbId: 3, rating: 0, imdbRating: 0 },
  { id: "movie_24", name: "Http TMDB", year: "2010", poster: `http://image.tmdb.org/t/p/w500/abcd1234.jpg`, backdrop: `${TMDB}/w999/abcd1234.jpg` },
  { id: "movie_25", name: "Cached path", year: "2010", poster: "http://other.invalid/api/images/tmdb/w500/abcd1234.jpg", backdrop: "http://elsewhere.invalid/api/images/proxy?u=abc&s=xyz", backdropHd: "http://portal.invalid/hd25.jpg" },
  { id: "movie_26", name: "Upper host", year: "2010", poster: `${TMDB}/W500/abcd1234.jpg`, logo: "http://portal.invalid/logo26.png" },
  { id: "movie_27", name: "Local Film", year: "2018", portalCategoryId: "local", poster: `${TMDB}/w500/local777.jpg`, tmdbId: 27 },
  { id: "movie_028", name: "Zero padded", year: "2000" },
  { id: "movie_30", name: "Pokémon: 日本 </script>   \"q\" \\", trimmedName: "Pokémon: 日本 </script>   \"q\" \\", year: "1998" },
  { id: "movie_31", name: "Ben 10: Alien Force", trimmedName: "Ben 10: Alien Force", year: "2008" },
  { id: "movie_32", name: "Urdu TV Show : Humsafar", trimmedName: null, year: "2011" },
  { id: "movie_33", name: "&TV : Bhabhiji Ghar Par Hain", trimmedName: "Bhabhiji Ghar Par Hain", year: "2015" },
  { id: "movie_34", name: "Mystery TV : Whodunit", trimmedName: "Whodunit", year: "2024" },
  { id: "movie_35", name: "Zee Telugu : Kumkuma Puvvu - Telugu HD", trimmedName: "Kumkuma Puvvu", year: "2014" },
  { id: "movie_36", name: "Star Wars : A New Hope", trimmedName: "Star Wars : A New Hope", year: "1977" },
  { id: "movie_37", name: "Colors of Love", trimmedName: "Colors of Love", year: "2012" },
  { id: "movie_38", name: "HINDI | Zee5 : Sobar", trimmedName: null, year: "2020" },
  { id: "series_1", type: "series", name: "Show One [Hindi]", trimmedName: "Show One", year: "2018", poster: `${TMDB}/w500/series01.jpg`, backdrop: `${TMDB}/w780/sback001.jpg`, overview: "Series overview", cast: "S cast", tmdbId: 300, rating: 7, ratingCount: 3, imdbId: "tt101", portalCategoryId: "20", runtime: 45 },
  { id: "series_2", type: "series", name: "Udaya Tv : Madumagalu", trimmedName: "Udaya Tv : Madumagalu", year: "2019", rating: 8.4 },
  { id: "series_3", type: "series", name: "Asianet : Mylanchi S07", trimmedName: "Mylanchi S07", year: "2021", portalCategoryId: "21" },
  { id: "series_4", type: "series", name: "Lost: Season 2", trimmedName: "Lost: Season 2", year: "2005", imdbRating: 8.3, imdbVotes: 5000, metascore: 85, rtRating: "88%" },
  { id: "series_5", type: "series", name: "Sony TV : CID", trimmedName: "CID", year: "1998" },
  { id: "series_6", type: "series", name: "Colors Marathi Show Three", trimmedName: "Show Three", year: null },
  { id: "series_007", type: "series", name: "Series with zero", year: "2020" },
];
// Cards Rust leaves to Node: a local picture, a name its case folding reads differently, no name.
const ODD: Meta[] = [
  { id: "movie_90", name: "Local Art", year: "2018", portalCategoryId: "local", poster: "local-art:5:poster:1" },
  { id: "movie_91", name: "KKin HD", trimmedName: "Kin", year: "2018" },
  { id: "movie_92", name: null, trimmedName: null, year: null },
  { id: "movie_93", name: "Local Logo", year: "2018", logo: "local-art:6:logo:2" },
];

// ---- the versions picker's groups ------------------------------------------------------------
const v = (id: string, name: string, extra: Meta = {}): Meta => ({ id, name, trimmedName: null, year: "2020", poster: `${TMDB}/w500/${id.replace("_", "")}abcd.jpg`, tmdbId: 1, ...extra });
const VARIANTS: Meta[] = [
  v("movie_100", "Heist - Hindi 1080p", { groupKey: "movie:v1", isRepresentative: 1, portalCategoryId: "10", imdbRating: 7.2, imdbVotes: 300 }),
  v("movie_101", "Heist - Tamil", { groupKey: "movie:v1", isRepresentative: 0, portalCategoryId: "11" }),
  v("movie_102", "Heist Telugu Dub HD", { groupKey: "movie:v1", isRepresentative: 0, portalCategoryId: "12" }),
  v("movie_103", "Heist - Hindi CAM", { groupKey: "movie:v1", isRepresentative: 0, portalCategoryId: "10" }),
  v("movie_104", "heist - lower", { groupKey: "movie:v1", isRepresentative: null, portalCategoryId: "10" }),
  v("movie_105", "Heist Ünïcode", { groupKey: "movie:v1", isRepresentative: 0, portalCategoryId: "10" }),
  v("movie_106", "Heist Same", { groupKey: "movie:v1", isRepresentative: 0, portalCategoryId: "13", originalLanguage: "en" }),
  v("movie_107", "Heist Same", { groupKey: "movie:v1", isRepresentative: 0, portalCategoryId: "13" }),
  v("movie_108", "Heist Sub", { groupKey: "movie:v1", isRepresentative: 0, portalCategoryId: null }),
  v("series_200", "Lost: Season 1", { type: "series", groupKey: "series:s1", isRepresentative: 1, portalCategoryId: "20" }),
  v("series_201", "Lost: Season 2", { type: "series", groupKey: "series:s1", isRepresentative: 0, portalCategoryId: "20" }),
  v("series_202", "Lost", { type: "series", groupKey: "series:s1", isRepresentative: 0, portalCategoryId: "20" }),
  v("series_203", "Lost: Season 1 - Hindi", { type: "series", groupKey: "series:s1", isRepresentative: 0, portalCategoryId: "21" }),
  v("series_204", "Lost: Season 2 - Hindi", { type: "series", groupKey: "series:s1", isRepresentative: 0, portalCategoryId: "21" }),
  v("series_210", "Other Show - Tamil", { type: "series", groupKey: "series:s2", isRepresentative: 1, portalCategoryId: "22" }),
  v("series_211", "Show S01", { type: "series", groupKey: "series:s2", isRepresentative: 0, portalCategoryId: "20" }),
  v("series_212", "Show-Complete", { type: "series", groupKey: "series:s2", isRepresentative: 0, portalCategoryId: "20" }),
  v("series_220", "Mix S01", { type: "series", groupKey: "series:s3", isRepresentative: 1, portalCategoryId: "20" }),
  v("series_221", "Mix S02", { type: "series", groupKey: "series:s3", isRepresentative: 0, portalCategoryId: "24" }),
  v("movie_230", "Saga S01", { groupKey: "movie:v2", isRepresentative: 1, portalCategoryId: "10" }),
  v("movie_231", "Saga S02 - Tamil", { groupKey: "movie:v2", isRepresentative: 0, portalCategoryId: "10" }),
  v("series_240", "Nil S01", { type: null, groupKey: "series:s4", isRepresentative: 1, portalCategoryId: "20" }),
  v("series_241", "Nil S02", { type: "series", groupKey: "series:s4", isRepresentative: 0, portalCategoryId: "20" }),
  v("movie_300", "No group", { groupKey: null }),
  v("movie_301", "Empty group", { groupKey: "" }),
  v("movie_310", "All hidden", { groupKey: "movie:v5", isRepresentative: 1 }),
  v("movie_400", "Local Version", { groupKey: "movie:v6", isRepresentative: 1, portalCategoryId: "local" }),
  v("movie_401", "Local Version - Hindi", { groupKey: "movie:v6", isRepresentative: 0, portalCategoryId: "10" }),
  v("movie_410", "KKin - Hindi", { groupKey: "movie:v7", isRepresentative: 1, portalCategoryId: "10" }),
  v("movie_411", "Kin - Tamil", { groupKey: "movie:v7", isRepresentative: 0, portalCategoryId: "11" }),
];

const GENRES: [string, string | null, "movie" | "series", number][] = [
  ["1_movie_10", "HINDI | MOVIES", "movie", 1], ["1_movie_11", "SOUTH | DUBBED", "movie", 1], ["1_movie_12", "TAMIL | MOVIES", "movie", 1], ["1_movie_13", "Kids", "movie", 1],
  ["1_series_20", "ENGLISH | SERIES", "series", 1], ["1_series_21", "HINDI | DUBBED", "series", 1], ["1_series_22", "TAMIL | SERIES", "series", 1], ["1_series_24", "MISC", "series", 1],
  ["2_movie_10", "ENGLISH | MOVIES", "movie", 2], ["2_movie_11", null, "movie", 2], ["2_series_20", "HINDI | SERIES", "series", 2], ["2_series_24", "GUJARATI | SERIES", "series", 2],
];
const MEDIA: [number, string, string, number, number, number | null, string | null][] = [
  [1, "movie", "1", 1920, 1080, 23.976, "h264"],
  [1, "movie", "2", 3840, 1600, null, null],
  [0, "movie", "3", 1280, 720, 25, "hevc"],
  [2, "movie", "3", 640, 480, 29.97, "mpeg2"],
  [1, "movie", "28", 720, 576, 50, "h264"],
  [1, "episode", "4", 640, 480, 29.97, "mpeg2"],
  [1, "movie", "100", 1920, 1080, 24, "h264"],
  [2, "movie", "100", 640, 480, 24, "xvid"],
  [1, "movie", "101", 1280, 720, 25, "hevc"],
  [0, "movie", "102", 3840, 2160, 60, "av1"],
  [1, "movie", "401", 1920, 800, 24, "av1"],
];

type Edits = { languages?: { add?: { spelling: string; language: string }[]; remove?: string[] }; tags?: { add?: string[]; remove?: string[] }; channels?: { add?: string[]; remove?: string[] } };
const EDITS: Edits = { channels: { add: ["Mystery TV"], remove: ["hum tv"] }, languages: { add: [{ spelling: "bhasha", language: "Hindi" }], remove: ["mal"] }, tags: { add: ["remux"], remove: ["hd"] } };

// ---- the helpers' names ----------------------------------------------------------------------
async function helperNames(): Promise<string[]> {
  const { CHANNELS } = await import("../../../src/content/channelNames");
  const names: string[] = [];
  let i = 0;
  for (const [canonical, aliases] of Object.entries(CHANNELS)) {
    for (const alias of [canonical.toLowerCase(), ...aliases]) {
      const form = i++ % 4;
      names.push(form === 0 ? `${alias} : Test Show` : form === 1 ? `${alias.toUpperCase()} | Test Show` : form === 2 ? `  ${alias.replace(/ /g, "  ")}:Test Show` : `${alias} - Test Show`);
    }
  }
  names.push(
    "Star Wars : A New Hope", "Colors of Love", "Zee5 : 2016", "Zee5 : (2016)", "Star Plus :", "A Plus : ", "&TV : x", "Zee5 :Hindi", "Zee5 : HD", "Zee5 : 4K Dual Audio",
    "Aha : Aha", "ary : x", "ARY Digital : Jhok Sarkar", "Hum : x", "HUM TV Drama : x", "geo tv | x", "Sun TV Tamil : x", "Sun TV : Sun Show",
    "Zee5 : Nbsp", "Zee5 :\nNewline", "Zee5 : Line Sep", "Zeeſ : x", "Zee5 : KKin", "Untold : x", "Mystery TV : Whodunit", "bol entertainment : Test", "Urdu TV Show : Humsafar", "Urdu 1 : x",
    "Movie - Hindi", "Movie (Tamil)", "Movie [Telugu]", "Movie - Eng Sub", "Movie Hindi Sub", "Movie - Hindi Dubbed 1080p", "Movie - South Dub", "Movie - Eng Dub", "The German Lesson - DUBBED", "The German Lesson - German",
    "Movie - Mal", "Movie - Ben", "Movie (Pun)", "Movie - Tam HD", "Movie - Kann", "Movie - Bangla", "Movie - Odia", "Movie - Gujrati", "Movie - Porteguese", "Movie Korean - Hindi", "Movie - Hindi - English Sub",
    "Movie - bhasha", "Movie - Hindi Subtitled", "Movie - HDCam", "Movie", "", "Movie - ", "- Hindi", "(Tamil)",
  );
  const categories = [
    "HINDI | DUBBED", "HINDI | WEB SERIES", "HINDI | MOVIES", "GUJARATI | MOVIES", "TAMIL | MOVIES", "TAMIL & TELUGU", "TAMIL AND TELUGU", "ENGLISH SUB", "ENGLISH | SUBS", "Hindi Subtitles",
    "SOUTH | DUBBED", "SOUTH DUBBED", "south indian dub", "BENGALI", "Bangla Serial", "KANNADA", "Kann", "Mal", "Ben", "URDU", "Urdu TV", "Chinese Dramas", "TURKISH DRAMAS", "Turkish", "Latin",
    "Punjabi Films", "Marathi", "Odia", "Oriya", "Assamese", "Sindhi", "Bhojpuri", "Nepali", "Sinhala", "Thai", "Korean | K-Drama", "Japanese Anime", "Spanish", "French", "German", "Italian", "Portuguese",
    "Russian", "Arabic", "Vietnamese", "Indonesian", "Malay", "Filipino", "Dutch", "Polish", "Swedish", "Persian", "Hebrew", "Greek", "Czech", "Romanian", "Hungarian", "Ukrainian", "Danish", "Finnish", "Norwegian",
    "Dzongkha", "Cree", "Abkhazian", "Ossetian", "Tibetan", "Inupiaq", "HİNDİ", "ĤINDI", "Hindi Dubbed", "hindi,tamil", "Hindi-Tamil", "Tamil/Hindi", "Documentaries", "Kids", "Sports", "4K Movies", "Dual Audio",
    "English | Hindi Dubbed", "EN | ENGLISH", "Subbed Hindi", "Hindi Subs", "Subtitled English", "Super Hindi", "Hindi Super Hit", "Tamil Dubbed Hindi", "Eng Dub",
  ];
  names.push(...categories, ...categories.map((c) => c.toLowerCase()));
  names.push("Hindi", "hindi", "Tamil", "Telugu", "Malayalam", "Kannada", "Bengali", "Punjabi", "Marathi", "Odia", "Gujarati", "Assamese", "Urdu", "Chinese", "Turkish", "English", "Nepali", "Klingon", "hi", "HINDI ");
  return names;
}

async function main() {
  const { initDB, sequelize } = await import("../../../src/db");
  await initDB();
  const { loadSettings, saveSetting } = await import("../../../src/config/settings");
  await loadSettings();
  await saveSetting("catalogSnapshot", false);
  const run = (sql: string, replacements: unknown[] = []) => sequelize.query(sql, { replacements });
  const rows = async (sql: string) => (await sequelize.query(sql))[0] as Record<string, unknown>[];
  const { ConfigProfile } = await import("../../../src/models/ConfigProfile");
  const { Genre } = await import("../../../src/models/Genre");
  const { ContentOverride } = await import("../../../src/models/ContentOverride");
  const { xtreamCache } = await import("../../../src/services/xtreamCache");
  const { setTitleWordEdits } = await import("../../../src/content/titleClean");

  // The titles.
  for (const m of [...CARDS, ...ODD, ...VARIANTS]) {
    const row: Meta = { type: m.id!.toString().startsWith("series") ? "series" : "movie", ...m };
    const cols = Object.keys(row);
    await run(`INSERT INTO content_meta (${cols.map((c) => `\`${c}\``).join(", ")}, createdAt, updatedAt) VALUES (${cols.map(() => "?").join(", ")}, ?, ?)`, [...Object.values(row), AT, AT]);
  }
  // Tags, written in rounds so a title's tags are not next to each other in the table.
  const genres = ["Drama", "Comedy", "Action", "Thriller", "Family"];
  const countries = ["India", "United States", "Pakistan"];
  const all = [...CARDS, ...ODD, ...VARIANTS];
  for (let round = 0; round < genres.length; round++) {
    for (const [i, m] of all.entries()) {
      if ((i + round) % 3 === 2 || round > (i % 5)) continue;
      await run("INSERT INTO content_genres (contentId, value, isRepresentative) VALUES (?, ?, ?)", [m.id, genres[(i + round) % genres.length], 1]);
    }
  }
  for (let round = 0; round < countries.length; round++) {
    for (const [i, m] of all.entries()) {
      if (i % 4 === 3 || round > (i % 3)) continue;
      await run("INSERT INTO content_countries (contentId, value, isRepresentative) VALUES (?, ?, ?)", [m.id, countries[(i + round) % countries.length], 1]);
    }
  }
  await run("INSERT INTO content_genres (contentId, value, isRepresentative) VALUES (?, NULL, 1)", ["movie_9"]);
  await run("INSERT INTO content_genres (contentId, value, isRepresentative) VALUES (?, ?, 1)", ["movie_9", "Drama \"x\""]);
  for (const [profile, type, id, w, h, fps, codec] of MEDIA) {
    await run("INSERT INTO media_info (profileId, itemType, itemId, width, height, fps, codec, createdAt, updatedAt) VALUES (?, ?, ?, ?, ?, ?, ?, ?, ?)", [profile, type, id, w, h, fps, codec, AT, AT]);
  }
  for (const [id, title, type, profileId] of GENRES) {
    await run("INSERT INTO genres (id, title, number, alias, censored, type, profileId, createdAt, updatedAt) VALUES (?, ?, 1, ?, 0, ?, ?, ?, ?)", [id, title, id, type, profileId, AT, AT]);
  }
  await Genre.update({ title: "touch" }, { where: { id: "none" } }); // clears the genres memo
  // Hidden titles; one that is not hidden and one that is not a title.
  for (const [key, type, hidden] of [["movie_103", "movie", true], ["movie_310", "movie", true], ["series_204", "series", true], ["movie_104", "movie", false], ["channel_5", "channel", true]] as const) {
    await ContentOverride.create({ item_key: key, item_type: type, hidden } as any);
  }
  const { getHiddenContentKeys } = await import("../../../src/content/overrides");
  const hidden = await getHiddenContentKeys();

  // Channel logos: Live TV's list, and the TMDB network logos kept in the cache.
  const channels: [string, string, string | null][] = [
    ["c1", "HUM TV HD", "humtv.png"], ["c2", "ZEE5", null], ["c3", "COLORS HD", "http://portal.invalid/logos/colors.png"], ["c4", "Udaya Tv India HD", "stalker_portal/misc/logos/udaya.png"],
    ["c5", "STAR PLUS", "starplus.png"], ["c6", "Asianet HD", null], ["c7", "SONY TV HD", "sony.png"], ["c8", "ZEE TELUGU HD", ""],
  ];
  for (const [id, name, logo] of channels) await run("INSERT INTO channels (id, name, logo, profileId, createdAt, updatedAt) VALUES (?, ?, ?, 1, ?, ?)", [id, name, logo, AT, AT]);
  await xtreamCache.set("channel_logos_tmdb", {
    Zee5: { logo: `${TMDB}/w154/zee5logo.png`, at: Date.now() },
    "HUM TV": { logo: `${TMDB}/w154/humtv999.png`, at: Date.now() },
    "Sony TV": { logo: null, at: Date.now() },
  });
  const { refreshChannelLogos, channelStampState } = await import("../../../src/content/channels");
  refreshChannelLogos();
  for (let i = 0; i < 200 && !(channelStampState().channelLogos["Zee5"]?.startsWith("=") && channelStampState().liveChannels.length > 0); i++) await new Promise((r) => setTimeout(r, 50));
  const stamp = channelStampState();
  if (!stamp.channelLogos["Zee5"]?.startsWith("=") || !stamp.liveChannels.includes("Colors")) throw new Error(`logos not loaded: ${JSON.stringify(stamp)}`);

  const setActive = async (active: number | null) => {
    await ConfigProfile.destroy({ where: {} });
    for (const id of [1, 2]) await run("INSERT INTO config_profiles (id, name, isActive, config, createdAt, updatedAt) VALUES (?, ?, ?, '{}', ?, ?)", [id, `P${id}`, active === id ? 1 : 0, AT, AT]);
    await ConfigProfile.update({ name: "touch" }, { where: { id: 99 } }); // clears the active-profile memo
  };

  const Hapi = await import("@hapi/hapi");
  const { serverConfig } = await import("../../../src/config/server");
  const { discoverRoutes } = await import("../../../src/routes/discover");
  const { createJWT } = await import("../../../src/auth/jwt");
  const server = Hapi.server({ routes: serverConfig.routes });
  server.route(discoverRoutes.filter((r) => r.path === "/api/user/list" || r.path === "/api/v2/discover/variants"));
  const authorization = `Bearer ${createJWT({ userId: 1, email: "anna@example.invalid", role: "user" }, 3600)}`;

  const originOf = (h: Record<string, string>) => `${h["x-forwarded-proto"] ?? "http"}://${h["x-forwarded-host"] ?? h.host}`;
  type Opts = { imageCacheGb?: number; headers?: Record<string, string>; edits?: Edits | null };
  const prepare = async (o: Opts, profile: number | null) => {
    await saveSetting("imageCacheGb", o.imageCacheGb ?? 200);
    setTitleWordEdits(o.edits ?? null);
    await setActive(profile);
  };

  const cards: unknown[] = [];
  const cardsCase = async (name: string, ids: string[], o: Opts & { profile?: number; node?: boolean } = {}) => {
    const profile = o.profile ?? 1;
    await prepare(o, profile);
    await run("DELETE FROM user_list");
    for (const [i, id] of ids.entries()) await run("INSERT INTO user_list (userId, profileId, contentId, addedAt) VALUES (1, ?, ?, ?)", [profile, id, 1_000_000_000 - i]);
    const headers = { ...(o.headers ?? HOST), authorization };
    const res = await server.inject({ method: "GET", url: "/api/user/list", headers });
    if (res.statusCode !== 200) throw new Error(`${name}: ${res.statusCode} ${res.payload}`);
    const data: unknown[] = JSON.parse(res.payload).data;
    cards.push({ name, ids, origin: originOf(o.headers ?? HOST), imageCacheGb: o.imageCacheGb ?? 200, profileId: profile, edits: o.edits ?? null, want: o.node ? null : data.map((d) => JSON.stringify(d)) });
    return data;
  };
  const everyCard = CARDS.map((m) => m.id as string);
  const shown = await cardsCase("every title", everyCard);
  if (shown.length !== everyCard.length) throw new Error(`${shown.length} cards for ${everyCard.length} titles`);
  await cardsCase("every title, image cache off, another address", everyCard, { imageCacheGb: 0, headers: OTHER });
  await cardsCase("every title, other profile", everyCard, { profile: 2 });
  await cardsCase("every title, the portal's word lists changed", everyCard, { edits: EDITS });
  await cardsCase("reversed, with unknown titles between", ["movie_nope", ...[...everyCard].reverse().slice(0, 12), "series_nope", "movie_1"]);
  await cardsCase("no titles", []);
  await cardsCase("a movie measured, a series with the same number not", ["series_1", "movie_1"]);
  await cardsCase("a local title with a TMDB picture", ["movie_27", "movie_1"]);
  await cardsCase("local picture", ["movie_1", "movie_90"]);
  await cardsCase("local logo", ["movie_93"]);
  await cardsCase("a name Rust cannot fold", ["movie_91"], { node: true });
  await cardsCase("a title without a name", ["movie_1", "movie_92"], { node: true });

  const variants: unknown[] = [];
  const variantsCase = async (name: string, id: string, o: Opts & { profile?: number | null; node?: boolean } = {}) => {
    const profile = o.profile === undefined ? 1 : o.profile;
    await prepare(o, profile);
    const res = await server.inject({ method: "GET", url: `/api/v2/discover/variants?id=${encodeURIComponent(id)}`, headers: o.headers ?? HOST });
    if (res.statusCode !== 200) throw new Error(`${name}: ${res.statusCode} ${res.payload}`);
    variants.push({ name, id, origin: originOf(o.headers ?? HOST), imageCacheGb: o.imageCacheGb ?? 200, profileId: profile, edits: o.edits ?? null, want: o.node ? null : res.payload });
  };
  await variantsCase("movie versions", "movie_100");
  await variantsCase("from a lesser version", "movie_102");
  await variantsCase("another profile", "movie_100", { profile: 2 });
  await variantsCase("no active profile", "movie_100", { profile: null });
  await variantsCase("the opened version is hidden", "movie_103");
  await variantsCase("season parts, one version per language", "series_200");
  await variantsCase("season parts, a full series replaces a part", "series_211");
  await variantsCase("a category without language joins the only known one", "series_220");
  await variantsCase("movies named like season parts", "movie_230");
  await variantsCase("a title without a type counts as a series", "series_240");
  await variantsCase("season parts, no active profile", "series_200", { profile: null });
  await variantsCase("no group", "movie_300");
  await variantsCase("empty group key", "movie_301");
  await variantsCase("unknown title", "movie_99999");
  await variantsCase("every version hidden", "movie_310");
  await variantsCase("another address, image cache off", "movie_100", { imageCacheGb: 0, headers: OTHER });
  await variantsCase("the portal's word lists changed", "movie_100", { edits: EDITS });
  await variantsCase("a local version", "movie_401");
  await variantsCase("a name Rust cannot fold", "movie_411", { node: true });
  if (!variants.some((c: any) => c.want === "{\"variants\":[]}")) throw new Error("no empty answer recorded");

  // The helpers, for the default lists and for changed ones.
  const { channelOf, languageOfCategory, languageCodeOfName } = await import("../../../src/content/titleClean");
  const { audioLanguageOf } = await import("../../../src/content/seasonParts");
  const names = await helperNames();
  const helperSet = (label: string, edits: Edits | null, list: string[]) => {
    setTitleWordEdits(edits);
    return { label, edits, names: list.map((n) => [n, channelOf(n), languageOfCategory(n), audioLanguageOf(n, undefined), audioLanguageOf("Some Movie", n), languageCodeOfName(n)]) };
  };
  const helpers = [helperSet("default lists", null, names), helperSet("changed lists", EDITS, names.slice(0, 120).concat(["Mystery TV : Whodunit", "HUM TV : x", "Movie - bhasha", "Movie - Mal", "Movie - HD remux"]))];
  setTitleWordEdits(null);

  const tables: Record<string, unknown> = {
    content_meta: await rows(`SELECT ${COLS.map((c) => `\`${c}\``).join(", ")} FROM content_meta ORDER BY rowid`),
    content_genres: await rows("SELECT contentId, value FROM content_genres ORDER BY rowid"),
    content_countries: await rows("SELECT contentId, value FROM content_countries ORDER BY rowid"),
    content_overrides: await rows("SELECT item_key, item_type, hidden FROM content_overrides ORDER BY rowid"),
    media_info: await rows("SELECT profileId, itemType, itemId, width, height, fps, codec FROM media_info ORDER BY rowid"),
    genres: await rows("SELECT id, title, type, profileId FROM genres ORDER BY rowid"),
  };
  const file = path.join(here, "cards.json");
  fs.writeFileSync(file, JSON.stringify({ secret: SECRET, logos: stamp.channelLogos, live: stamp.liveChannels, hidden, tables, cards, variants, helpers }) + "\n");
  const size = fs.statSync(file).size;
  if (size > 400_000) throw new Error(`cards.json is ${size} bytes`);
  console.log(`cards.json: ${CARDS.length} titles, ${cards.length} card cases, ${variants.length} variants cases, ${helpers.reduce((n, h) => n + h.names.length, 0)} helper names, ${size} bytes`);
  await sequelize.close();
}

main().then(() => process.exit(0), (e) => { console.error(e); process.exit(1); });
