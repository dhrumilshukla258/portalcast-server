// Writes rust/tests/cases/admin-content.json: what Admin › Content manager (src/routes/contentmanager/genres.ts and
// items.ts: the categories and titles of a list, a new category, a new order, a rename, hide, move, a reset) answers
// and stores in each situation. Per case: the tables before, the request, who asks, Node's answer and the two override
// tables after it. rust/crates/admin/src/admin_content.rs and rust/src/override_store.rs must do the same. Where they do otherwise
// on purpose, `differs` says why and `answer` and `after` are what Rust must give; `node` keeps what Node answered.
// `left`: Node answers, Rust gives no answer (it leaves the request to Node).
//
// Nothing leaves this process: the network is shut before anything of src/ is loaded. Invented titles only.
// Run: node scripts/in-temp.mjs rust/tests/cases/gen-admin-content.ts
import "./provider-stand-in"; // first: from here on no connection leaves this machine
import fs from "fs";
import os from "os";
import path from "path";

(globalThis as any).fetch = () => { throw new Error("a generator tried to reach the network"); };
const folder = fs.mkdtempSync(path.join(os.tmpdir(), "pc-gen-admin-content-"));
for (const k of Object.keys(process.env)) if (/^(ADMIN|SMTP|FRONT|RUST)_/.test(k)) delete process.env[k];
process.env.JWT_SECRET = "test-secret-for-the-parity-cases-only-0123456789";
process.env.SQLITE_DB_PATH = folder;
const here = path.dirname(new URL(import.meta.url).pathname.replace(/^\/([A-Za-z]:)/, "$1"));

// Time stands still, so that rows and the id of a new category (vcat_<ms>) can be compared.
const RealDate = Date;
const NOW = RealDate.UTC(2026, 11, 22, 10, 0, 0, 250);
class StoodDate extends RealDate {
  constructor(...args: any[]) { if (args.length) super(...(args as [any])); else super(NOW); }
  static now() { return NOW; }
}
globalThis.Date = StoodDate as DateConstructor;
const stamp = (ms: number) => new RealDate(ms).toISOString().replace("T", " ").replace("Z", " +00:00");
const OLD = stamp(RealDate.UTC(2026, 10, 1, 8, 0, 0, 0));

type Row = Record<string, any>;
type Tables = { genre_overrides: Row[]; content_overrides: Row[] };
type World = {
  /** The active provider profile (a row of config_profiles); null: none is active. */
  profile?: number | null;
  genres?: Row[]; channels?: Row[];
  /** Lists of the cache table: key -> the array it holds (or any JSON). */
  cache?: Record<string, unknown>;
  /** content_meta rows for the figures: [type, portalCategoryId, groupKey]. */
  meta?: [string, string | null, string | null][];
  genre_overrides?: Row[]; content_overrides?: Row[];
};
type Differs = { why: string; status?: number; error?: string; after?: (before: Tables, node: Tables) => Tables; id?: string };
type Case = { name: string; ask: string; body?: unknown; who?: "admin" | "viewer"; world?: World; differs?: Differs; left?: string };

// ---- rows -----------------------------------------------------------------------------------------------------
const genre = (id: string, type: string, profileId: number | null = 1, title = `Category ${id}`): Row =>
  ({ id: `${profileId === null ? "" : `${profileId}_`}${type}_${id}`, title, number: 1, alias: id, censored: 0, type, profileId, createdAt: OLD, updatedAt: OLD });
const channel = (n: number, tv: string | null, name: string | null = `Channel ${n}`, profileId = 1): Row =>
  ({ id: `${profileId}_${n}`, name, cmd: "ffrt http://127.0.0.1/ch", tv_genre_id: tv, number: n, profileId, createdAt: OLD, updatedAt: OLD });
const go = (genre_key: string, extra: Row = {}): Row =>
  ({ genre_key, display_name: null, hidden: 0, sort_order: null, virtual: 0, virtual_title: null, holds: null, createdAt: OLD, updatedAt: OLD, ...extra });
const co = (item_key: string, extra: Row = {}): Row =>
  ({ item_key, item_type: item_key.split("_")[0], display_name: null, hidden: 0, target_category_id: null, original_category_id: null, sort_order: null, createdAt: OLD, updatedAt: OLD, ...extra });
const movie = (id: number | string, name: string | null, category: string | number): Row => ({ stream_id: id, name, category_id: category });
const show = (id: number | string, name: string | null, category: string | number): Row => ({ series_id: id, name, category_id: category });
const rows = (n: number, make: (i: number) => Row): Row[] => Array.from({ length: n }, (_, i) => make(i + 1));

const BASE: World = {
  profile: 1,
  genres: [genre("10", "movie"), genre("11", "movie"), genre("12", "movie"), genre("20", "series"), genre("21", "series"), genre("1", "channel"), genre("2", "channel")],
  channels: [channel(1, "1"), channel(2, "1"), channel(3, "2"), channel(4, null)],
  cache: {
    vod_streams_10: [movie(100, "Alpha Film", 10), movie(101, "Beta Film", 10), movie(102, "Gamma Film", "10")],
    vod_streams_11: [movie(110, "Delta Film", 11)],
    vod_streams_12: [],
    series_list_20: [show(200, "Alpha Show", 20), show(201, "Beta Show", 20)],
    series_list_21: [show(210, "Gamma Show", 21)],
  },
  meta: [["movie", "10", "g1"], ["movie", "10", "g2"], ["series", "10", "g3"], ["series", "20", "g4"], ["movie", "11", null], ["movie", "", "g5"], ["movie", "local", "g6"], ["movie", null, "g7"]],
};
const w = (more: World): World => ({ ...BASE, ...more });

const CASES: Case[] = [
  // ---- the categories of a list ----
  { name: "movies", ask: "GET /genres?type=movie" },
  { name: "series", ask: "GET /genres?type=series" },
  { name: "channels", ask: "GET /genres?type=channel" },
  { name: "movies, renamed, hidden, ordered", ask: "GET /genres?type=movie", world: w({ genre_overrides: [go("p1:movie_10", { display_name: "Mine" }), go("p1:movie_11", { hidden: 1, sort_order: 0 }), go("p1:movie_12", { sort_order: 5 }), go("p1:series_20", { display_name: "Not movies" })] }) },
  { name: "movies, an old row without a profile, and an own one", ask: "GET /genres?type=movie", world: w({ genre_overrides: [go("movie_10", { display_name: "Old 10" }), go("movie_11", { display_name: "Old 11", hidden: 1 }), go("p1:movie_11", { display_name: "Own 11" }), go("p2:movie_12", { display_name: "Other profile" })] }) },
  { name: "movies, own categories", ask: "GET /genres?type=movie", world: w({ genre_overrides: [go("p1:movie_vcat_1", { virtual: 1, virtual_title: "Picks", sort_order: 2 }), go("movie_vcat_2", { virtual: 1, virtual_title: null }), go("p1:movie_vcat_3", { virtual: 1, virtual_title: "Own", sort_order: 0 }), go("movie_vcat_3", { virtual: 1, virtual_title: "Old" }), go("p2:movie_vcat_4", { virtual: 1, virtual_title: "Other" }), go("p1:series_vcat_5", { virtual: 1, virtual_title: "Shows" })], content_overrides: [co("movie_100", { target_category_id: "vcat_1", original_category_id: "10" }), co("movie_101", { target_category_id: "vcat_1", original_category_id: "10" }), co("series_200", { target_category_id: "vcat_5" })] }) },
  { name: "movies, an own category over an old one is first in the list", ask: "GET /genres?type=movie", world: w({ genre_overrides: [go("movie_vcat_3", { virtual: 1, virtual_title: "Old" }), go("p1:movie_vcat_3", { virtual: 1, virtual_title: "Own" })] }) },
  { name: "movies, what a category holds", ask: "GET /genres?type=movie", world: w({ genre_overrides: [go("p1:vod_10", { holds: "series" }), go("p1:vod_11", { holds: "both" }), go("p1:vod_12", { holds: "movie" }), go("p2:vod_11", { holds: "series" }), go("p1:vod_20", { holds: "bogus" })] }) },
  { name: "series, what a category holds", ask: "GET /genres?type=series", world: w({ genre_overrides: [go("p1:vod_20", { holds: "movie" }), go("p1:vod_21", { holds: "series" })] }) },
  { name: "movies, no profile is active", ask: "GET /genres?type=movie", world: w({ profile: null, genres: [genre("10", "movie", 1), genre("11", "movie", 2), genre("12", "movie", null)], genre_overrides: [go("movie_10", { display_name: "Old" }), go("p1:vod_10", { holds: "series" })] }) },
  { name: "movies, sort orders tie and mix", ask: "GET /genres?type=movie", world: w({ genre_overrides: [go("p1:movie_10", { sort_order: 3 }), go("p1:movie_11", { sort_order: 3 }), go("p1:movie_12", { sort_order: -2 }), go("p1:movie_vcat_1", { virtual: 1, virtual_title: "V", sort_order: 3 }), go("p1:movie_vcat_2", { virtual: 1, virtual_title: "W" })] }) },
  { name: "movies, the all category and odd titles", ask: "GET /genres?type=movie", world: w({ genres: [genre("*", "movie", 1, "All"), genre("10", "movie", 1, null as any), genre("11", "movie", 1, 'Zoë "Q" </script> 日本  ')] }) },
  { name: "movies, a name of nothing and blanks", ask: "GET /genres?type=movie", world: w({ genre_overrides: [go("p1:movie_10", { display_name: "" }), go("p1:movie_11", { display_name: " " })] }) },
  { name: "movies, no categories", ask: "GET /genres?type=movie", world: w({ genres: [], cache: {} }) },
  { name: "channels, renamed, hidden and ordered", ask: "GET /genres?type=channel", world: w({ genre_overrides: [go("p1:channel_1", { display_name: "News", sort_order: 1 }), go("p1:channel_2", { hidden: 1, sort_order: 0 }), go("p1:channel_vcat_9", { virtual: 1, virtual_title: "Own" })] }) },
  { name: "channels of other profiles count too", ask: "GET /genres?type=channel", world: w({ channels: [channel(1, "1", "A", 1), channel(2, "1", "B", 2), channel(3, "1", "C", 3)] }) },
  { name: "movies, a list in the cache that is no list", ask: "GET /genres?type=movie", world: w({ cache: { vod_streams_10: "text", vod_streams_11: { a: 1 }, vod_streams_12: null } }) },
  { name: "no type", ask: "GET /genres" },
  { name: "another type", ask: "GET /genres?type=episode" },
  { name: "movies, by a viewer", ask: "GET /genres?type=movie", who: "viewer" },
  { name: "a big list of categories", ask: "GET /genres?type=movie", world: w({ genres: rows(25, (i) => genre(String(i), "movie")), genre_overrides: rows(12, (i) => go(`p1:movie_${i * 2}`, { sort_order: 60 - i })), cache: { vod_streams_5: [movie(1, "A", 5)] } }) },

  // ---- the titles of a category ----
  { name: "movies of a category", ask: "GET /items?type=movie&category_id=10" },
  { name: "movies of a category, with overrides", ask: "GET /items?type=movie&category_id=10", world: w({ content_overrides: [co("movie_100", { display_name: "Renamed", sort_order: 2 }), co("movie_101", { hidden: 1, sort_order: 1 }), co("movie_102", { target_category_id: "11", original_category_id: "10" })] }) },
  { name: "movies of a category, with titles moved in", ask: "GET /items?type=movie&category_id=11", world: w({ content_overrides: [co("movie_100", { target_category_id: "11", original_category_id: "10", sort_order: 0 }), co("movie_101", { target_category_id: "11", original_category_id: "10", display_name: "Beta moved", hidden: 1 }), co("movie_999", { target_category_id: "11", original_category_id: "10" }), co("movie_110", { target_category_id: "11", original_category_id: "11" }), co("series_200", { target_category_id: "11", original_category_id: "20" })] }) },
  { name: "movies of a category, a title moved in from a category with no list", ask: "GET /items?type=movie&category_id=11", world: w({ content_overrides: [co("movie_500", { target_category_id: "11", original_category_id: "77" }), co("movie_501", { target_category_id: "11", original_category_id: null })] }) },
  { name: "movies of an own category", ask: "GET /items?type=movie&category_id=vcat_1", world: w({ genre_overrides: [go("p1:movie_vcat_1", { virtual: 1, virtual_title: "Picks" })], content_overrides: [co("movie_100", { target_category_id: "vcat_1", original_category_id: "10", sort_order: 1 }), co("movie_110", { target_category_id: "vcat_1", original_category_id: "11", display_name: "Mine", hidden: 1, sort_order: 0 }), co("movie_999", { target_category_id: "vcat_1", original_category_id: "10" }), co("movie_101", { target_category_id: "vcat_2", original_category_id: "10" })] }) },
  { name: "an own category with nothing in it", ask: "GET /items?type=movie&category_id=vcat_9" },
  { name: "series of a category", ask: "GET /items?type=series&category_id=20" },
  { name: "series of an own category", ask: "GET /items?type=series&category_id=vcat_5", world: w({ content_overrides: [co("series_200", { target_category_id: "vcat_5", original_category_id: "20" }), co("series_210", { target_category_id: "vcat_5", original_category_id: "21", sort_order: 0 })] }) },
  { name: "channels of a category", ask: "GET /items?type=channel&category_id=1" },
  { name: "channels of a category, with overrides", ask: "GET /items?type=channel&category_id=1", world: w({ content_overrides: [co("channel_1", { display_name: "One", sort_order: 1 }), co("channel_2", { hidden: 1, sort_order: 0 })] }) },
  { name: "all channels", ask: "GET /items?type=channel" },
  { name: "a category no channel has", ask: "GET /items?type=channel&category_id=9" },
  { name: "a category of channels, an own category asks too", ask: "GET /items?type=channel&category_id=vcat_3", world: w({ content_overrides: [co("channel_3", { target_category_id: "vcat_3", original_category_id: "2" })] }) },
  { name: "movies, no category", ask: "GET /items?type=movie" },
  { name: "series, no category", ask: "GET /items?type=series" },
  { name: "movies, a category with no list", ask: "GET /items?type=movie&category_id=99" },
  { name: "movies, ids in other forms", ask: "GET /items?type=movie&category_id=30", world: w({ cache: { vod_streams_30: [movie("a1", "Letters", 30), { name: "No id", category_id: 30 }, { stream_id: 7 }, movie(8, null, "x")] } }) },
  { name: "movies, an odd list", ask: "GET /items?type=movie&category_id=30", world: w({ cache: { vod_streams_30: { a: 1 } } }), left: "Node cannot map what is no list" },
  { name: "movies, a list with a number that is not whole", ask: "GET /items?type=movie&category_id=30", world: w({ cache: { vod_streams_30: [{ stream_id: 7, name: "Half", category_id: 1.5 }] } }), left: "a number JavaScript may write otherwise" },
  { name: "movies, by a viewer", ask: "GET /items?type=movie&category_id=10", who: "viewer" },
  { name: "items, another type", ask: "GET /items?type=episode&category_id=10" },
  { name: "items, no type", ask: "GET /items" },
  { name: "movies, a big category", ask: "GET /items?type=movie&category_id=40", world: w({ cache: { vod_streams_40: rows(150, (i) => movie(4000 + i, `Film ${i}`, 40)) }, content_overrides: rows(120, (i) => co(`movie_${4000 + i}`, { sort_order: 120 - i, hidden: i % 100 === 0 ? 1 : 0 })) }) },

  // ---- a new category ----
  { name: "new category, movies", ask: "POST /genres/movie", body: { title: "  Picks  " } },
  { name: "new category, series", ask: "POST /genres/series", body: { title: "Shows" } },
  { name: "new category, no profile", ask: "POST /genres/movie", body: { title: "Picks" }, world: w({ profile: null }) },
  { name: "new category, more is sent", ask: "POST /genres/movie", body: { title: "Picks", hidden: true, sort_order: 4, virtual_title: "x" } },
  { name: "new category, channels", ask: "POST /genres/channel", body: { title: "Picks" } },
  { name: "new category, another type", ask: "POST /genres/episode", body: { title: "Picks" } },
  { name: "new category, no title", ask: "POST /genres/movie", body: {} },
  { name: "new category, a blank title", ask: "POST /genres/movie", body: { title: " \t " } },
  { name: "new category, an empty title", ask: "POST /genres/movie", body: { title: "" } },
  { name: "new category, by a viewer", ask: "POST /genres/movie", body: { title: "Picks" }, who: "viewer" },
  { name: "new category, no body", ask: "POST /genres/movie", differs: { why: "Node fails on a request with no body (500)", status: 400, error: "Invalid request body" } },
  { name: "new category, a title that is no text", ask: "POST /genres/movie", body: { title: 5 }, differs: { why: "Node fails on a title that is no text (500)", status: 400, error: "Title required" } },
  { name: "new category, a title of 201 letters", ask: "POST /genres/movie", body: { title: "x".repeat(201) }, differs: { why: "Node stores any length", status: 400, error: "Names are 200 letters at most", after: (b) => b } },
  { name: "new category, a title of 200 letters", ask: "POST /genres/movie", body: { title: "y".repeat(200) } },
  { name: "new category, the same millisecond", ask: "POST /genres/movie", body: { title: "Picks" }, world: w({ genre_overrides: [go(`p1:movie_vcat_${NOW}`, { virtual: 1, virtual_title: "First" })] }), differs: { why: "Node fails when two are made in one millisecond (500); this takes the next free number", id: `vcat_${NOW + 1}` } },

  // ---- a new order of categories ----
  { name: "order categories, new rows", ask: "PUT /genres/movie/reorder", body: { order: [{ id: "11", sort_order: 0 }, { id: "10", sort_order: 1 }, { id: "12", sort_order: 2 }] } },
  { name: "order categories, names and hidden stay", ask: "PUT /genres/movie/reorder", body: { order: [{ id: "11", sort_order: 0 }, { id: "10", sort_order: 1 }, { id: "vcat_1", sort_order: 2 }] }, world: w({ genre_overrides: [go("p1:movie_10", { display_name: "Mine", sort_order: 5 }), go("p1:movie_11", { hidden: 1 }), go("p1:movie_vcat_1", { virtual: 1, virtual_title: "Picks", sort_order: 9 }), go("movie_12", { display_name: "Old" })] }) },
  { name: "order categories, the same order again", ask: "PUT /genres/movie/reorder", body: { order: [{ id: "10", sort_order: 0 }, { id: "11", sort_order: 1 }] }, world: w({ genre_overrides: [go("p1:movie_10", { sort_order: 0 }), go("p1:movie_11", { sort_order: 1 })] }) },
  { name: "order categories, an old row stays and an own one is made", ask: "PUT /genres/movie/reorder", body: { order: [{ id: "10", sort_order: 3 }] }, world: w({ genre_overrides: [go("movie_10", { display_name: "Old", sort_order: 1 })] }) },
  { name: "order categories, no profile", ask: "PUT /genres/series/reorder", body: { order: [{ id: "20", sort_order: 1 }] }, world: w({ profile: null }) },
  { name: "order categories, channels", ask: "PUT /genres/channel/reorder", body: { order: [{ id: "2", sort_order: 0 }, { id: "1", sort_order: 1 }] } },
  { name: "order categories, an id twice", ask: "PUT /genres/movie/reorder", body: { order: [{ id: "10", sort_order: 0 }, { id: "10", sort_order: 4 }] } },
  { name: "order categories, nothing", ask: "PUT /genres/movie/reorder", body: { order: [] } },
  { name: "order categories, another type", ask: "PUT /genres/episode/reorder", body: { order: [] } },
  { name: "order categories, by a viewer", ask: "PUT /genres/movie/reorder", body: { order: [{ id: "10", sort_order: 0 }] }, who: "viewer" },
  { name: "order categories, an entry fails half-way", ask: "PUT /genres/movie/reorder", body: { order: [{ id: "10", sort_order: 0 }, { id: "11", sort_order: 1 }, null, { id: "12", sort_order: 2 }] }, differs: { why: "Node stores the first two and then fails (500); nothing is stored", status: 400, error: "Invalid order", after: (b) => b } },
  { name: "order categories, no order", ask: "PUT /genres/movie/reorder", body: {}, differs: { why: "Node fails on a request with no order (500)", status: 400, error: "Invalid order" } },
  { name: "order categories, a sort order that is no number", ask: "PUT /genres/movie/reorder", body: { order: [{ id: "10", sort_order: 0 }, { id: "11", sort_order: "x" }] }, differs: { why: "Node stores the text", status: 400, error: "Invalid order", after: (b) => b } },
  { name: "order categories, a sort order that is not whole", ask: "PUT /genres/movie/reorder", body: { order: [{ id: "10", sort_order: 1.5 }] }, differs: { why: "Node stores the fraction", status: 400, error: "Invalid order", after: (b) => b } },
  { name: "order categories, an id of 101 letters", ask: "PUT /genres/movie/reorder", body: { order: [{ id: "i".repeat(101), sort_order: 1 }] }, differs: { why: "Node stores any length", status: 400, error: "Invalid order", after: (b) => b } },
  { name: "order categories, an id that is a number", ask: "PUT /genres/movie/reorder", body: { order: [{ id: 10, sort_order: 1 }] }, differs: { why: "Node takes the number for its text", status: 400, error: "Invalid order", after: (b) => b } },

  // ---- a category changed ----
  { name: "rename a category", ask: "PUT /genres/movie/10", body: { display_name: "Mine", hidden: false } },
  { name: "rename a category, its place in the list stays", ask: "PUT /genres/movie/10", body: { display_name: "Mine", hidden: false }, world: w({ genre_overrides: [go("p1:movie_10", { sort_order: 4, hidden: 1 })] }) },
  { name: "hide a category, name and place stay", ask: "PUT /genres/movie/10", body: { display_name: "Kept", hidden: true }, world: w({ genre_overrides: [go("p1:movie_10", { display_name: "Kept", sort_order: 4 })] }) },
  { name: "hide a category, it had no row", ask: "PUT /genres/series/20", body: { display_name: null, hidden: true } },
  { name: "change a category to what it is", ask: "PUT /genres/movie/10", body: { display_name: "Mine", hidden: true }, world: w({ genre_overrides: [go("p1:movie_10", { display_name: "Mine", hidden: 1, sort_order: 1 })] }) },
  { name: "rename a category, a name of nothing", ask: "PUT /genres/movie/10", body: { display_name: "", hidden: false } },
  { name: "rename a category, nothing sent", ask: "PUT /genres/movie/10", body: {} },
  { name: "rename a category, an old row stays and an own one is made", ask: "PUT /genres/movie/10", body: { display_name: "Own", hidden: false }, world: w({ genre_overrides: [go("movie_10", { display_name: "Old", sort_order: 2 })] }) },
  { name: "rename a category, no profile", ask: "PUT /genres/movie/10", body: { display_name: "Mine", hidden: false }, world: w({ profile: null }) },
  { name: "rename an own category", ask: "PUT /genres/movie/vcat_1", body: { display_name: null, hidden: false, virtual_title: "Better" }, world: w({ genre_overrides: [go("p1:movie_vcat_1", { virtual: 1, virtual_title: "Picks", sort_order: 3 })] }) },
  { name: "rename an own category, no title sent", ask: "PUT /genres/movie/vcat_1", body: { display_name: "Ignored", hidden: true }, world: w({ genre_overrides: [go("p1:movie_vcat_1", { virtual: 1, virtual_title: "Picks", sort_order: 3 })] }) },
  { name: "rename a category, a channel group", ask: "PUT /genres/channel/1", body: { display_name: "News", hidden: false } },
  { name: "rename a category, an id with other letters", ask: "PUT /genres/movie/%E6%97%A5%E6%9C%AC%20%22q%22", body: { display_name: "Japan", hidden: false } },
  { name: "rename a category, another type", ask: "PUT /genres/episode/10", body: { display_name: "Mine" } },
  { name: "rename a category, by a viewer", ask: "PUT /genres/movie/10", body: { display_name: "Mine", hidden: false }, who: "viewer" },
  { name: "rename a category, no body", ask: "PUT /genres/movie/10" },
  // The lists say 0 or 1 for `hidden` once there is a row; the web app sends that back.
  { name: "rename a category, hidden as the list says it: 0", ask: "PUT /genres/movie/10", body: { display_name: "Mine", hidden: 0 }, world: w({ genre_overrides: [go("p1:movie_10", { display_name: "Old", sort_order: 4 })] }) },
  { name: "rename a category, hidden as the list says it: 1", ask: "PUT /genres/movie/10", body: { display_name: "Mine", hidden: 1 }, world: w({ genre_overrides: [go("p1:movie_10", { hidden: 1 })] }) },
  { name: "rename a category, hidden is 1 and it had no row", ask: "PUT /genres/movie/10", body: { display_name: "Mine", hidden: 1 } },
  { name: "rename a category, a name that is no text", ask: "PUT /genres/movie/10", body: { display_name: 5, hidden: false }, differs: { why: "Node stores the number", status: 400, error: "Invalid name", after: (b) => b } },
  { name: "rename a category, hidden in words", ask: "PUT /genres/movie/10", body: { display_name: "x", hidden: "yes" }, differs: { why: "Node fails on words that are no truth (500)", status: 400, error: "hidden must be true or false", after: (b) => b } },
  { name: "rename a category, a name of 201 letters", ask: "PUT /genres/movie/10", body: { display_name: "n".repeat(201), hidden: false }, differs: { why: "Node stores any length", status: 400, error: "Names are 200 letters at most", after: (b) => b } },
  { name: "rename a category, an id of 101 letters", ask: "PUT /genres/movie/" + "i".repeat(101), body: { display_name: "x", hidden: false }, differs: { why: "Node stores any length", status: 400, error: "Ids are 100 letters at most", after: (b) => b } },
  { name: "rename an own category, a title that is no text", ask: "PUT /genres/movie/vcat_1", body: { virtual_title: 5 }, world: w({ genre_overrides: [go("p1:movie_vcat_1", { virtual: 1, virtual_title: "Picks" })] }), differs: { why: "Node stores the number", status: 400, error: "Invalid name", after: (b) => b } },

  // ---- what a category holds ----
  { name: "holds, series", ask: "PUT /genres/movie/10", body: { holds: "series" } },
  { name: "holds, both, over another", ask: "PUT /genres/series/10", body: { holds: "both" }, world: w({ genre_overrides: [go("p1:vod_10", { holds: "series" })] }) },
  { name: "holds, auto takes the row away", ask: "PUT /genres/movie/10", body: { holds: "auto" }, world: w({ genre_overrides: [go("p1:vod_10", { holds: "series" })] }) },
  { name: "holds, null with no row", ask: "PUT /genres/movie/10", body: { holds: null } },
  { name: "holds, auto with no row", ask: "PUT /genres/movie/10", body: { holds: "auto" } },
  { name: "holds, no profile", ask: "PUT /genres/movie/10", body: { holds: "movie" }, world: w({ profile: null }) },
  { name: "holds, channels", ask: "PUT /genres/channel/1", body: { holds: "movie" } },
  { name: "holds, another word", ask: "PUT /genres/movie/10", body: { holds: "episode" } },
  { name: "holds, a number", ask: "PUT /genres/movie/10", body: { holds: 5 } },
  { name: "holds, a name is sent too", ask: "PUT /genres/movie/10", body: { holds: "movie", display_name: "Ignored", hidden: true } },
  { name: "holds, by a viewer", ask: "PUT /genres/movie/10", body: { holds: "movie" }, who: "viewer" },

  // ---- order back to the provider's ----
  { name: "reset the order", ask: "DELETE /genres/movie/order", world: w({ genre_overrides: [go("p1:movie_10", { sort_order: 1 }), go("p1:movie_11", { sort_order: 2, display_name: "Named" }), go("p1:movie_12", { sort_order: 3, hidden: 1 }), go("p1:movie_vcat_1", { virtual: 1, virtual_title: "Picks", sort_order: 4 }), go("movie_13", { sort_order: 5 }), go("movie_14", { sort_order: 6, display_name: "Old" }), go("p2:movie_10", { sort_order: 7 }), go("p1:series_20", { sort_order: 8 }), go("p1:vod_10", { holds: "series" }), go("p1:movie_15", { display_name: "Named" })] }) },
  { name: "reset the order, no profile", ask: "DELETE /genres/series/order", world: w({ profile: null, genre_overrides: [go("p1:series_20", { sort_order: 1 }), go("series_21", { sort_order: 2 }), go("series_22", { sort_order: 3, display_name: "Old" })] }) },
  { name: "reset the order, nothing is ordered", ask: "DELETE /genres/movie/order", world: w({ genre_overrides: [go("p1:movie_10", { display_name: "Named" })] }) },
  { name: "reset the order, a name of nothing is no name", ask: "DELETE /genres/movie/order", world: w({ genre_overrides: [go("p1:movie_10", { display_name: "", sort_order: 1 })] }) },
  { name: "reset the order, channels", ask: "DELETE /genres/channel/order", world: w({ genre_overrides: [go("p1:channel_1", { sort_order: 1 }), go("p1:channel_2", { sort_order: 0, hidden: 1 })] }) },
  { name: "reset the order, another type", ask: "DELETE /genres/episode/order" },
  { name: "reset the order, by a viewer", ask: "DELETE /genres/movie/order", who: "viewer", world: w({ genre_overrides: [go("p1:movie_10", { sort_order: 1 })] }) },

  // ---- a category given back ----
  { name: "reset a category", ask: "DELETE /genres/movie/10", world: w({ genre_overrides: [go("p1:movie_10", { display_name: "Mine", sort_order: 1 }), go("p1:movie_11", { display_name: "Other" })] }) },
  { name: "reset a category, an old row goes too", ask: "DELETE /genres/movie/10", world: w({ genre_overrides: [go("p1:movie_10", { display_name: "Mine" }), go("movie_10", { display_name: "Old" }), go("p2:movie_10", { display_name: "Other profile" })] }) },
  { name: "reset a category, it had no row", ask: "DELETE /genres/movie/10" },
  { name: "delete an own category, its titles go back", ask: "DELETE /genres/movie/vcat_1", world: w({ genre_overrides: [go("p1:movie_vcat_1", { virtual: 1, virtual_title: "Picks" })], content_overrides: [co("movie_100", { target_category_id: "vcat_1", original_category_id: "10" }), co("movie_101", { target_category_id: "vcat_1", original_category_id: "10", display_name: "Named", sort_order: 2 }), co("movie_102", { target_category_id: "vcat_1", original_category_id: "10", hidden: 1 }), co("movie_103", { target_category_id: "vcat_2", original_category_id: "10" }), co("series_200", { target_category_id: "vcat_1", original_category_id: "20" }), co("movie_104", { display_name: "Not in it" })] }) },
  { name: "delete an own category, an old row", ask: "DELETE /genres/movie/vcat_1", world: w({ genre_overrides: [go("movie_vcat_1", { virtual: 1, virtual_title: "Picks" })], content_overrides: [co("movie_100", { target_category_id: "vcat_1", original_category_id: "10" })] }) },
  { name: "delete an own category, with no profile", ask: "DELETE /genres/series/vcat_5", world: w({ profile: null, genre_overrides: [go("series_vcat_5", { virtual: 1, virtual_title: "Shows" })], content_overrides: [co("series_200", { target_category_id: "vcat_5", original_category_id: "20" })] }) },
  { name: "reset a category, titles of a plain category stay", ask: "DELETE /genres/movie/11", world: w({ genre_overrides: [go("p1:movie_11", { display_name: "Mine" })], content_overrides: [co("movie_100", { target_category_id: "11", original_category_id: "10" })] }) },
  { name: "reset a category, another type", ask: "DELETE /genres/episode/10" },
  { name: "reset a category, by a viewer", ask: "DELETE /genres/movie/10", who: "viewer", world: w({ genre_overrides: [go("p1:movie_10", { display_name: "Mine" })] }) },

  // ---- a title changed ----
  { name: "rename a title", ask: "PUT /items/movie/100", body: { display_name: "Renamed", hidden: false, target_category_id: null, original_category_id: null } },
  { name: "rename a title, its place in the list stays", ask: "PUT /items/movie/100", body: { display_name: "Renamed", hidden: false, target_category_id: null, original_category_id: "10" }, world: w({ content_overrides: [co("movie_100", { sort_order: 3 })] }) },
  { name: "hide a title", ask: "PUT /items/movie/100", body: { display_name: null, hidden: true, target_category_id: null, original_category_id: "10" } },
  { name: "move a title", ask: "PUT /items/movie/100", body: { display_name: null, hidden: false, target_category_id: "11", original_category_id: "10" }, world: w({ content_overrides: [co("movie_100", { sort_order: 3 })] }) },
  { name: "move a title into an own category", ask: "PUT /items/series/200", body: { display_name: "Named", hidden: false, target_category_id: "vcat_5", original_category_id: "20" } },
  { name: "change a title to what it is", ask: "PUT /items/movie/100", body: { display_name: "Same", hidden: true, target_category_id: "11", original_category_id: "10" }, world: w({ content_overrides: [co("movie_100", { display_name: "Same", hidden: 1, target_category_id: "11", original_category_id: "10", sort_order: 1 })] }) },
  { name: "change a channel", ask: "PUT /items/channel/3", body: { display_name: "Three", hidden: false, target_category_id: "1", original_category_id: "2" } },
  { name: "change a title, only a name", ask: "PUT /items/movie/100", body: { display_name: "Only" } },
  { name: "change a title, nothing sent", ask: "PUT /items/movie/100", body: {} },
  { name: "change a title, more is sent", ask: "PUT /items/movie/100", body: { display_name: "x", sort_order: 9, item_type: "series", item_key: "movie_1", createdAt: "x" } },
  { name: "change a title, an id with other letters", ask: "PUT /items/series/%E6%97%A5", body: { display_name: "Day", hidden: false } },
  { name: "change a title, another type", ask: "PUT /items/episode/100", body: { display_name: "Mine" } },
  { name: "change a title, by a viewer", ask: "PUT /items/movie/100", body: { display_name: "Mine" }, who: "viewer" },
  { name: "change a title, no body", ask: "PUT /items/movie/100", differs: { why: "Node fails on a request with no body (500)", status: 400, error: "Invalid request body" } },
  { name: "change a title, a name that is no text", ask: "PUT /items/movie/100", body: { display_name: 5 }, differs: { why: "Node stores the number", status: 400, error: "Invalid name", after: (b) => b } },
  { name: "change a title, a name of 201 letters", ask: "PUT /items/movie/100", body: { display_name: "n".repeat(201) }, differs: { why: "Node stores any length", status: 400, error: "Names are 200 letters at most", after: (b) => b } },
  { name: "change a title, a category of 101 letters", ask: "PUT /items/movie/100", body: { target_category_id: "c".repeat(101) }, differs: { why: "Node stores any length", status: 400, error: "Ids are 100 letters at most", after: (b) => b } },
  { name: "change a title, a category that is a number", ask: "PUT /items/movie/100", body: { target_category_id: 11 } },
  { name: "change a title, as a list with numbers says it", ask: "PUT /items/movie/100", body: { display_name: "Named", hidden: 0, target_category_id: null, original_category_id: 10 }, world: w({ content_overrides: [co("movie_100", { sort_order: 3 })] }) },
  { name: "change a title, hidden as the list says it: 1", ask: "PUT /items/movie/100", body: { display_name: "Named", hidden: 1, target_category_id: "11", original_category_id: "10" }, world: w({ content_overrides: [co("movie_100", { hidden: 1, target_category_id: "11", original_category_id: "10" })] }) },
  { name: "change a title, a category that is a truth", ask: "PUT /items/movie/100", body: { target_category_id: true }, differs: { why: "Node stores the truth as a number", status: 400, error: "Invalid category", after: (b) => b } },
  { name: "change a title, hidden in words", ask: "PUT /items/movie/100", body: { hidden: "yes" }, differs: { why: "Node stores the word as a truth", status: 400, error: "hidden must be true or false", after: (b) => b } },

  // ---- a new order of titles ----
  { name: "order titles, new rows", ask: "PUT /items/movie/10/reorder", body: { order: [{ id: "102", sort_order: 0 }, { id: "100", sort_order: 1 }, { id: "101", sort_order: 2 }] } },
  { name: "order titles, names, hiding and moving stay", ask: "PUT /items/movie/11/reorder", body: { order: [{ id: "110", sort_order: 0 }, { id: "100", sort_order: 1 }, { id: "101", sort_order: 2 }] }, world: w({ content_overrides: [co("movie_100", { display_name: "Named", target_category_id: "11", original_category_id: "10", sort_order: 7 }), co("movie_101", { hidden: 1, target_category_id: "11", original_category_id: "10" })] }) },
  { name: "order titles, the same order again", ask: "PUT /items/movie/10/reorder", body: { order: [{ id: "100", sort_order: 0 }, { id: "101", sort_order: 1 }] }, world: w({ content_overrides: [co("movie_100", { sort_order: 0 }), co("movie_101", { sort_order: 1 })] }) },
  { name: "order titles, an own category", ask: "PUT /items/movie/vcat_1/reorder", body: { order: [{ id: "101", sort_order: 0 }, { id: "100", sort_order: 1 }] }, world: w({ content_overrides: [co("movie_100", { target_category_id: "vcat_1", original_category_id: "10" })] }) },
  { name: "order titles, channels", ask: "PUT /items/channel/1/reorder", body: { order: [{ id: "2", sort_order: 0 }, { id: "1", sort_order: 1 }] } },
  { name: "order titles, series", ask: "PUT /items/series/20/reorder", body: { order: [{ id: "201", sort_order: 0 }, { id: "200", sort_order: 1 }] } },
  { name: "order titles, nothing", ask: "PUT /items/movie/10/reorder", body: { order: [] } },
  { name: "order titles, another type", ask: "PUT /items/episode/10/reorder", body: { order: [] } },
  { name: "order titles, by a viewer", ask: "PUT /items/movie/10/reorder", body: { order: [{ id: "100", sort_order: 0 }] }, who: "viewer" },
  { name: "order titles, an entry fails half-way", ask: "PUT /items/movie/10/reorder", body: { order: [{ id: "100", sort_order: 0 }, { id: "101", sort_order: 1 }, null, { id: "102", sort_order: 2 }] }, differs: { why: "Node stores the first two and then fails (500); nothing is stored", status: 400, error: "Invalid order", after: (b) => b } },
  { name: "order titles, no order", ask: "PUT /items/movie/10/reorder", body: {}, differs: { why: "Node fails on a request with no order (500)", status: 400, error: "Invalid order" } },
  { name: "order titles, a category of 101 letters", ask: "PUT /items/movie/" + "c".repeat(101) + "/reorder", body: { order: [{ id: "100", sort_order: 0 }] }, differs: { why: "Node stores any length", status: 400, error: "Ids are 100 letters at most", after: (b) => b } },

  // ---- a title given back ----
  { name: "reset a title", ask: "DELETE /items/movie/100", world: w({ content_overrides: [co("movie_100", { display_name: "Named", sort_order: 1 }), co("movie_101", { hidden: 1 })] }) },
  { name: "reset a title, it had no row", ask: "DELETE /items/movie/100" },
  { name: "reset a channel", ask: "DELETE /items/channel/1", world: w({ content_overrides: [co("channel_1", { display_name: "One" })] }) },
  { name: "reset a title, another type", ask: "DELETE /items/episode/100" },
  { name: "reset a title, by a viewer", ask: "DELETE /items/movie/100", who: "viewer", world: w({ content_overrides: [co("movie_100", { display_name: "Named" })] }) },
];

async function main() {
  const { initDB, sequelize } = await import("../../../src/db");
  const { createJWT } = await import("../../../src/auth/jwt");
  const { xtreamCache, clearXtreamMem } = await import("../../../src/services/xtreamCache");
  const { ConfigProfile } = await import("../../../src/models/ConfigProfile");
  const { Genre } = await import("../../../src/models/Genre");
  const { GenreOverride } = await import("../../../src/models/GenreOverride");
  const { ContentOverride } = await import("../../../src/models/ContentOverride");
  await initDB();
  const Hapi = await import("@hapi/hapi");
  const { genreRoutes } = await import("../../../src/routes/contentmanager/genres");
  const { itemRoutes } = await import("../../../src/routes/contentmanager/items");
  const server = Hapi.server();
  server.route([...genreRoutes, ...itemRoutes].map((r) => ({ ...r, path: `/api/admin${r.path.replace("/api/admin", "")}` })));
  const tokens = {
    admin: createJWT({ userId: 1, email: "person1@example.org", role: "admin" } as any),
    viewer: createJWT({ userId: 2, email: "person2@example.org", role: "user" } as any),
  };

  const run = (sql: string, replacements: unknown[] = []) => sequelize.query(sql, { replacements });
  const insert = async (table: string, list: Row[]) => {
    for (const row of list) {
      const names = Object.keys(row);
      await run(`INSERT INTO ${table} (${names.map((n) => `\`${n}\``).join(", ")}) VALUES (${names.map(() => "?").join(", ")})`, Object.values(row));
    }
  };
  const tables = async (): Promise<Tables> => {
    const out: any = {};
    for (const t of ["genre_overrides", "content_overrides"]) {
      const all = (await sequelize.query(`SELECT * FROM ${t} ORDER BY rowid`, { type: "SELECT" as any })) as Row[];
      out[t] = all;
    }
    return out;
  };

  const out: any[] = [];
  for (const c of CASES) {
    const world = c.world ?? BASE;
    for (const t of ["config_profiles", "genres", "channels", "xtream_cache", "content_meta", "genre_overrides", "content_overrides"]) await run(`DELETE FROM ${t}`);
    clearXtreamMem();
    for (const id of [1, 2]) {
      await run("INSERT INTO config_profiles (id, name, isActive, config, createdAt, updatedAt) VALUES (?, ?, ?, '{}', ?, ?)", [id, `P${id}`, world.profile === id ? 1 : 0, OLD, OLD]);
    }
    await insert("genres", world.genres ?? []);
    await insert("channels", world.channels ?? []);
    for (const [key, value] of Object.entries(world.cache ?? {})) await xtreamCache.set(key, value);
    (world.meta ?? []).forEach(([type, portalCategoryId, groupKey], i) => insert("content_meta", [{ id: `m${i}`, type, portalCategoryId, groupKey, createdAt: OLD, updatedAt: OLD }]));
    await insert("genre_overrides", world.genre_overrides ?? []);
    await insert("content_overrides", world.content_overrides ?? []);
    // Node keeps memos that the models' own writes clear: touch each model once.
    await ConfigProfile.update({ name: "touch" }, { where: { id: 99 } });
    await Genre.update({ title: "touch" }, { where: { id: "none" } });
    await GenreOverride.update({ display_name: "touch" }, { where: { genre_key: "none" } });
    await ContentOverride.update({ display_name: "touch" }, { where: { item_key: "none" } });

    const start = await tables();
    const [method, url] = c.ask.split(" ");
    const who = c.who ?? "admin";
    const res = await server.inject({
      method, url: `/api/admin${url}`, headers: { authorization: `Bearer ${tokens[who]}`, "content-type": "application/json" },
      ...(c.body === undefined ? {} : { payload: JSON.stringify(c.body) }),
    });
    const node = await tables();
    const entry: any = { name: c.name, method, path: `/api/admin${url}`, who, ...(c.body === undefined ? {} : { body: c.body }), ...(c.world ? { world: { ...world, genre_overrides: undefined, content_overrides: undefined } } : {}), before: start, answer: { status: res.statusCode, json: res.payload }, after: node };
    if (c.left) {
      entry.left = c.left;
      delete entry.answer;
      entry.node = { status: res.statusCode, json: res.payload };
    } else if (c.differs) {
      const { why, status, error, after, id } = c.differs;
      entry.differs = why;
      entry.node = { status: res.statusCode, json: res.payload };
      if (after) entry.after = after(start, node);
      if (error) entry.answer = { status, json: JSON.stringify({ error }) };
      else if (id) {
        const key = JSON.parse(res.payload)?.key;
        if (res.statusCode === 200) throw new Error(`${c.name}: Node answered`);
        entry.answer = { status: 200, json: JSON.stringify({ id, key: `p1:movie_${id}` }) };
        entry.after = { ...node, genre_overrides: [...node.genre_overrides, go(`p1:movie_${id}`, { virtual: 1, virtual_title: "Picks", createdAt: stamp(NOW), updatedAt: stamp(NOW) })] };
        void key;
      }
    } else if (res.statusCode >= 500) throw new Error(`${c.name}: ${res.payload}`);
    if (c.differs && !c.differs.id && entry.node.status === entry.answer.status && entry.node.json === entry.answer.json && JSON.stringify(entry.after) === JSON.stringify(node)) throw new Error(`${c.name}: no difference any more`);
    if (JSON.stringify(entry.after) === JSON.stringify(start)) delete entry.after;
    out.push(entry);
  }
  const bytes = JSON.stringify(out).length;
  console.log(bytes);
  if (bytes > 380_000) throw new Error(`${bytes} bytes: too large`);
  fs.writeFileSync(path.join(here, "admin-content.json"), `{"now":${NOW},"base":${JSON.stringify({ ...BASE, genre_overrides: undefined, content_overrides: undefined })},"cases":[\n${out.map((c) => JSON.stringify(c)).join(",\n")}\n]}\n`);
  console.log(`${out.length} cases, ${out.filter((c) => c.differs).length} of them otherwise on purpose, ${out.filter((c) => c.left).length} left to Node, ${bytes} bytes`);
  await sequelize.close();
}

main().then(() => { fs.rmSync(folder, { recursive: true, force: true }); process.exit(0); }, (e) => { console.error(e); process.exit(1); });
