// Writes rust/tests/cases/provider-xtream.json: what the Xtream client asks a provider, when, and what it
// makes of the answers, for rust/crates/provider/src/provider_xtream.rs. As gen-provider-stalker.ts (its header says how a
// sequence is written), with the REAL providers/xtream-client.ts, profileIds.ts and portalPace.ts, and
// provider-stand-in.ts in place of the network.
//
// `rust`: where Rust does better on purpose, by hand. It is checked as strictly as the rest.
// `wire`: one request as it is on a real socket of this machine. The account stands in the addresses, so
// every name and word here is invented.
// Run: node scripts/in-temp.mjs rust/tests/cases/gen-provider-xtream.ts
import crypto from "crypto";
import fs from "fs";
import http from "http";
import { createRequire } from "module";
import os from "os";
import path from "path";
import { clock, failures, HTML, meter, ourClock, play, readTexts, settle, standIn, type Asked, type Portal, type Reply, type Step } from "./provider-stand-in";

process.env.SQLITE_DB_PATH = fs.mkdtempSync(path.join(os.tmpdir(), "pc-gen-provider-xtream-"));
process.env.JWT_SECRET = crypto.randomBytes(24).toString("hex");
process.env.LOG_LEVEL = "silent";
for (const name of ["PROVIDER_TIMEOUT", "API_RETRIES", "API_TIMEOUT", "PORTAL_BACKGROUND_GAP_MS", "CB_FAILURE_THRESHOLD", "CB_FAILURE_WINDOW_MS", "CB_COOLDOWN_MS", "PORTALCAST_FRONT_TOKEN", "HTTP_PROXY", "HTTPS_PROXY", "ALL_PROXY", "http_proxy", "https_proxy", "all_proxy"]) delete process.env[name];
const here = path.dirname(new URL(import.meta.url).pathname.replace(/^\/([A-Za-z]:)/, "$1"));

const j = (value: unknown, more: Partial<Reply> = {}): Reply => ({ body: JSON.stringify(value), ...more });
const VOD = [
  { num: 1, name: "Zebra", stream_type: "movie", stream_id: 501, stream_icon: "http://img.invalid/z.jpg", rating: "7.1", rating_5based: 3.6, added: "1700000300", category_id: "12", container_extension: "mkv" },
  { num: 2, name: "apple", stream_id: "502", stream_icon: "", rating: 6, added: 1700000100, category_id: 13, container_extension: "mp4", duration_secs: "5400" },
  { num: 3, name: "Éclair", stream_id: 503, stream_icon: null, rating: null, added: "", category_id: null, container_extension: null, duration_secs: 119 },
  { num: 4, name: "Apple", stream_id: 504, added: "1700000300" },
];
const SERIES = [
  { num: 1, name: "The Show", series_id: 9, cover: "http://img.invalid/s.jpg", plot: " A plot. ", cast: "Ann, Bob", director: "", genre: "Drama", releaseDate: "2019-04-01", last_modified: "1700000900", rating: "8", category_id: "21", backdrop_path: [] },
  { num: 2, name: "Another", series_id: "10", cover: null, plot: null, releaseDate: " 2001 ", added: "1700000100", country: "\tUK\n", category_id: 22 },
  { num: 3, name: "Bare", series_id: 11 },
];
const EPISODES = {
  "1": [
    { id: "9001", episode_num: 1, title: "Pilot", container_extension: "mkv", info: { duration_secs: 3000, plot: "First", movie_image: "http://img.invalid/e.jpg", releaseDate: "2019-04-01", director: "Dee", cast: "Cat" }, season: 1 },
    { id: 9002, episode_num: "2", title: "", container_extension: "", info: { duration: "00:41:31" }, season: 1 },
    { id: "9003", episode_num: "x3", info: [], season: 1 },
  ],
  "10": [{ id: "9101", episode_num: 1, title: "Late", container_extension: "avi" }],
  "2": [{ id: "9010", episode_num: 1, title: "Two", container_extension: "ts", info: { duration: "42" } }],
};
const SHOW = { seasons: [], info: { name: "The Show", cover: "http://img.invalid/s.jpg", plot: "Of the show", cast: "", director: "Dan", genre: "Drama", releaseDate: "2018-01-01", rating: "8", category_id: "21" }, episodes: EPISODES };
const FILM = { info: { name: "Zebra", cover_big: "", movie_image: "http://img.invalid/z.jpg", duration: "01:30:29", releasedate: "2017-05-05", genre: "Action", cast: "Eve", plot: " Stripes ", rating: 0 }, movie_data: { stream_id: 501, name: "Zebra!", container_extension: "mkv" } };
const LISTINGS = [
  { id: "1", title: "TmV3cw==", start: "2027-01-15 08:00:00", end: "2027-01-15 09:00:00", start_timestamp: "1800000000", stop_timestamp: "1800003600" },
  { id: "2", title: "Plain title!", start: "2027-01-15 09:00:00", end: "2027-01-15  10:30:00" },
  { id: "3", title: "w4lwaXNvZGU=", start_timestamp: 1800009000, stop_timestamp: 0, end: "2027-13-40 25:61:61" },
];
const GROUPS = [{ category_id: "12", category_name: "News", parent_id: 0 }, { category_id: 13, category_name: null }, {}];
const CHANNELS = [{ num: 1, name: "One", stream_id: 71, stream_icon: "http://img.invalid/1.png", category_id: "12" }, { name: "Two", stream_id: "72", num: "2", category_id: 13 }, {}];
const ANSWERS: Record<string, unknown> = {
  "": { user_info: { auth: 1, status: "Active", exp_date: "1830000000" }, server_info: {} },
  get_live_categories: GROUPS, get_vod_categories: GROUPS, get_series_categories: GROUPS, get_live_streams: CHANNELS,
  get_vod_streams: VOD, get_series: SERIES, get_vod_info: FILM, get_series_info: SHOW, get_short_epg: { epg_listings: LISTINGS },
};
type Over = (a: Asked) => Reply | undefined;
const usual = (over: Over = () => undefined): Portal => (a) => ({ after: 40, ...(over(a) ?? j(ANSWERS[a.q.action ?? ""])) });

interface Sequence { name: string; profile?: Record<string, unknown>; slot?: number; portal?: Portal; steps: Step[] }
const s = (at: number, op: string, args: any = undefined, bg = false): Step => ({ at, op, ...(args === undefined ? {} : { args }), ...(bg ? { bg } : {}) });
const sequences: Sequence[] = [];
const add = (name: string, steps: Step[], portal?: Portal, more: Partial<Sequence> = {}) => sequences.push({ name, steps, portal, ...more });
const list = (page: number, more: any = {}) => ({ category: "12", page, ...more });
const by = (action: string, reply: Reply): Over => (a) => ((a.q.action ?? "") === action ? reply : undefined);
/** Everything of one title. */
const of = (movieId: unknown, more: any = {}) => ({ category: "*", page: 1, movieId, ...more });
const all = (more: any = {}) => ({ category: "*", page: 1, ...more });

// Every failure, for a list, a title's own answer, links, the guide of a channel, and the background.
const first = (reply: Reply): Over => { let done = false; return () => (done ? undefined : ((done = true), reply)); };
const always = (reply: Reply): Over => () => reply;
for (const [name, over] of failures(first, always)) {
  add(`a list: ${name}`, [s(0, "movies", list(1)), s(400_000, "movies", list(1))], usual(over()));
  add(`a film: ${name}`, [s(0, "movies", of(501)), s(400_000, "movies", of(501))], usual(over()));
  add(`links: ${name}`, [s(0, "movie_link", { id: 501, series: "0" }), s(300_000, "series_link", { id: 9001, series: "9" })], usual(over()));
  add(`the guide: ${name}`, [s(0, "epg", { id: "71" }), s(300_000, "epg", { id: "71" })], usual(over()));
  add(`in the background: ${name}`, [s(0, "series", list(1), true), s(10, "channels", undefined, true)], usual(over()));
}

// What is asked, and what comes of it.
const ops: [string, any?][] = [
  ["channel_groups"], ["channels"], ["movie_groups"], ["series_groups"], ["token"],
  ["channel_link", { cmd: "http://tv.invalid/live/u/p/71.m3u8" }], ["channel_link", { cmd: "a\"b", start: 5, end: 9 }], ["vod_link", { cmd: "http://tv.invalid/x.mkv" }],
  ["epg", { id: "71" }], ["epg", { id: "71", date: "2027-01-15" }],
  ["movies", {}], ["movies", all()], ["movies", all({ category: 0 })], ["movies", { category: "0", page: "1" }], ["movies", { category: "", page: 0 }], ["movies", { category: null, page: null }], ["movies", all({ category: 12 })],
  ...["added", "Latest", "oldest", "name", "ALPHABETIC", "rating", ""].map((sort): [string, any] => ["movies", all({ sort })]),
  ["movies", all({ search: "APPLE" })], ["movies", all({ search: "éc", sort: "name" })], ["movies", all({ search: "none of them" })], ["movies", all({ search: "" })],
  ["movies", of(501)], ["movies", of("501")], ["movies", of("0")], ["movies", of(0)], ["movies", of("x")],
  ["movies", of(9, { episodeId: "9002" })], ["movies", of("9", { seasonId: "1", episodeId: 9001 })], ["movies", of(9, { episodeId: 77 })], ["movies", of(9, { episodeId: 0 })], ["movies", of("0", { episodeId: 9010 })], ["movies", of(0, { episodeId: 9010 })], ["movies", of(9, { episodeId: "9101" })],
  ["series", {}], ["series", all({ category: "21" })], ["series", all({ sort: "added" })], ["series", all({ sort: "oldest" })], ["series", all({ sort: "name" })], ["series", all({ search: "SHOW" })],
  ["series", of(9)], ["series", of("9", { seasonId: "1" })], ["series", of(9, { seasonId: 1 })], ["series", of(9, { seasonId: 1, page: 2 })], ["series", of(9, { seasonId: "7" })], ["series", of(9, { seasonId: 10 })], ["series", of(9, { seasonId: 0 })], ["series", of(9, { seasonId: "0" })], ["series", of(0, { seasonId: 1 })], ["series", of("0", { seasonId: "1" })], ["series", of(9, { episodeId: 9001 })],
  ["movie_link", { id: 501, series: "0" }], ["movie_link", { id: "501", series: "", cmd: "x" }], ["movie_link", { id: "x" }], ["movie_link", { id: 5, download: 1 }],
  ["series_link", { id: 9001, series: "9" }], ["series_link", { id: "9101", series: 9 }], ["series_link", { id: 9002, series: "9" }], ["series_link", { id: 1, series: "9" }], ["series_link", { id: 9001 }], ["series_link", { id: 9001, series: null }],
];
ops.forEach(([op, args], i) => add(`asked for ${op} ${i}`, [s(0, op, args)]));
const EVERY = [s(0, "channels"), s(0, "movies", list(1)), s(0, "movies", of(501)), s(0, "series", of(9, { seasonId: 1 })), s(0, "movies", of(9, { episodeId: 9001 })), s(0, "series_link", { id: 9001, series: "9" })];
add("over https, an account to be encoded", EVERY, usual(), { profile: { https: true, port: "8443", username: "ann b", password: "p&q/é" } });
add("without an account", EVERY, usual(), { profile: { username: "", password: "" } });

// Pages of a list.
const MANY = Array.from({ length: 33 }, (_, i) => ({ name: `T${i}`, stream_id: i + 1, added: String(1700000000 + ((i * 7) % 11)), container_extension: "mp4" }));
for (const page of [1, 2, 3, 4, "2", "x", -1, 1.5, "-3", 1e9]) add(`page ${JSON.stringify(page)} of 33`, [s(0, "movies", all({ page }))], usual(by("get_vod_streams", j(MANY))));
add("equal times keep their order", [s(0, "movies", all({ sort: "added" })), s(0, "movies", all({ page: 3, sort: "oldest" }))], usual(by("get_vod_streams", j(MANY))));

// Sharing, and what is kept.
add("the same list at once is one request", [s(0, "movies", list(1)), s(10, "movies", list(2)), s(20, "movies", list(1, { category: 12, sort: "name" })), s(50, "movies", list(1))]);
add("lists are kept for six hours", [s(0, "movies", list(1)), s(21_600_000, "movies", list(1)), s(21_600_041, "movies", list(1)), s(21_610_001, "movies", list(1)), s(21_610_100, "movies", list(2))]);
add("the guide of a channel is not kept", [s(0, "epg", { id: "71" }), s(10, "epg", { id: "71" }), s(1000, "epg", { id: "71" })]);
add("forgotten", [s(0, "channels"), s(0, "movies", list(1)), s(1000, "clear"), s(1001, "channels"), s(1001, "movies", list(1))]);
add("forgotten while asking: the request is shared all the same", [s(0, "channels"), s(10, "clear"), s(11, "channels"), s(100, "channels")]);
add("a title's own answer is kept, for its links too", [s(0, "movies", of(501)), s(100, "movie_link", { id: 501, series: "0" }), s(200, "series", of(9)), s(300, "series_link", { id: 9001, series: "9" }), s(400, "movies", of(9, { episodeId: 9001 }))]);
const LISTS: [string, any?][] = [["channel_groups"], ["channels"], ["movie_groups"], ["series_groups"], ["movies", list(1)], ["series", list(1)]];
for (const [name, reply] of [["an error page", HTML], ["the account refused", j({ user_info: { auth: 0 } })], ["an object", { body: "{}" }]] as [string, Reply][]) {
  const once = (): Over => { const seen = new Set<string>(); return (a) => (seen.has(a.q.action ?? "") ? undefined : (seen.add(a.q.action ?? ""), reply)); };
  add(`${name} is no empty list, and asked for again after a minute`, [0, 60_039, 60_041, 60_100].flatMap((at) => LISTS.map(([op, args]) => s(at, op, args))), usual(once()));
}
add("a provider without titles has empty lists", LISTS.map(([op, args]) => s(0, op, args)), usual(always({ body: "[]" })));
const refusedTwice = (): Over => { let n = 0; return () => (n++ < 2 ? j({ user_info: { auth: 0 } }) : undefined); };
add("an answer that is not about a title is asked for again", [s(0, "movie_link", { id: 501, series: "0" }), s(100, "movie_link", { id: 501, series: "0" }), s(200, "movies", of(501)), s(300, "movies", of(501)), s(400, "movies", of(501))], usual(refusedTwice()));
add("idle or not", [s(0, "idle", { ms: 30_000 }), s(0, "channels"), s(10, "idle", { ms: 0 }), s(100, "idle", { ms: 30_000 }), s(30_000, "idle", { ms: 30_000 }), s(30_001, "idle", { ms: 30_000 })]);
add("twelve at once all go out", Array.from({ length: 12 }, (_, i) => s(0, "epg", { id: String(i + 1) })));

// The background, the pause after 429, the breaker.
const guides = (n: number, at: number) => Array.from({ length: n }, (_, i) => s(at, "epg", { id: String(i + 1) }, true));
const nth = (which: number[], reply: Reply): Over => { let n = 0; return () => (which.includes(n++) ? reply : undefined); };
add("the background: one at a time", [...guides(4, 0), s(100, "channels")]);
add("the background: 429 with a time", guides(3, 0), usual(nth([1], { status: 429, body: "", retry: "7" })));
add("the background: six times 429 is enough", guides(2, 0), usual(nth([0, 1, 2, 3, 4, 5], { status: 429, body: "", retry: "1" })));
add("a person's 429 pauses the background", [s(0, "channels"), ...guides(2, 100)], usual(nth([0], { status: 429, body: "", retry: "30" })));
const titles = (n: number, at: number) => Array.from({ length: n }, (_, i) => s(at + i * 100, "movies", of(100 + i)));
const DOWN: Reply = { status: 503, body: "" };
add("five failures open the breaker, half a minute later one may try", [...titles(7, 0), s(31_000, "channels"), s(31_100, "movie_groups")], usual(always(DOWN)));
add("open: what is kept answers", [s(0, "movies", list(1)), ...titles(5, 100), s(700, "movies", list(1)), s(700, "movies", list(2)), s(700, "movies", list(1, { sort: "name" })), s(700, "channels"), s(700, "movie_link", { id: 5, series: "0" }), s(700, "epg", { id: "71" }), s(40_000, "channels")], usual((a) => (a.at > 0 && a.at < 30_000 ? DOWN : undefined)));
add("an error page is no failure for the breaker", titles(7, 0), usual(always(HTML)));

// Odd answers.
const shapes: [string, string, string, any][] = [
  ["a film: info a list", "get_vod_info", `{"info":[],"movie_data":{"container_extension":"avi"}}`, of(501)],
  ["a film: no info", "get_vod_info", `{"movie_data":{"stream_id":5}}`, of(501)],
  ["a film: info null", "get_vod_info", `{"info":null,"movie_data":null}`, of(501)],
  ["a film: a list", "get_vod_info", `[]`, of(501)], ["a film: a full list", "get_vod_info", `[1]`, of(501)],
  ["a film: every field", "get_vod_info", `{"info":{"name":0,"cover_big":"c","category_id":5,"added":"17x","rating":7.50,"duration_secs":"119","duration":5,"description":"D","plot":"P","director":"\\u00a0Dir ","actors":"A","cast":"C","releasedate":"1999","country":"US","genre":"G","container_extension":"m4v"},"movie_data":{"name":"M"}}`, of(501)],
  ["a film: times that are none", "get_vod_info", `{"info":{"added":"soon","duration":"ten"}}`, of(501)],
  ["a film: a short time", "get_vod_info", `{"info":{"duration":"00:00:30","added":-5.9}}`, of(501)], ["a film: minutes and seconds", "get_vod_info", `{"info":{"duration":"12:30"}}`, of(501)],
  ["a film: the time a number", "get_vod_info", `{"info":{"duration":90}}`, of(501)], ["a film: the plot a number", "get_vod_info", `{"info":{"plot":5}}`, of(501)],
  ["a film: the year a number", "get_vod_info", `{"info":{"releasedate":2001}}`, of(501)], ["a film: actors a list", "get_vod_info", `{"info":{"cast":["A"]}}`, of(501)],
  ["a list: null among them", "get_vod_streams", `[{"stream_id":1,"name":"a"},null]`, all()],
  ["a list: other things among them", "get_vod_streams", `[5,"x",[1],true,{"stream_id":[1,[2,null]],"name":{"a":1},"container_extension":{}}]`, all()],
  ["a list: an object", "get_vod_streams", `{"1":{"stream_id":1}}`, all()], ["a list: empty", "get_vod_streams", `[]`, all()], ["a list: empty, sorted", "get_vod_streams", `[]`, all({ sort: "name", search: "x" })],
  ["a list: a name that is none, searched", "get_vod_streams", `[{"name":"a"},{"name":null}]`, all({ search: "a" })], ["a list: a name that is a number, searched", "get_vod_streams", `[{"name":7}]`, all({ search: "7" })],
  ["a list: names that are none, sorted", "get_vod_streams", `[{"name":null,"stream_id":2},{"stream_id":1}]`, all({ sort: "name" })], ["a list: one name that is none, sorted", "get_vod_streams", `[{"name":null,"stream_id":2}]`, all({ sort: "name" })],
  ["a list: times as numbers and text", "get_vod_streams", `[{"stream_id":1,"added":"12abc"},{"stream_id":2,"added":"0x1f"},{"stream_id":3,"added":" 13.9"},{"stream_id":4,"added":true},{"stream_id":5,"added":1e21},{"stream_id":6,"added":"-3","duration_secs":-30},{"stream_id":7,"duration_secs":"x"}]`, all()],
  ["a list: escapes", "get_vod_streams", `[{"name":"Caf\\u00e9 \\/ \\ud83d","stream_id":"a\\"b","container_extension":"m\\u0070\\n"}]`, all()],
  ["a show: episodes a list, odd ones among them", "get_series_info", `{"episodes":[[{"id":1,"title":"a"}],[{"id":2,"episode_num":"4b"}],5,null]}`, of(9)],
  ["a show: the second of a list", "get_series_info", `{"episodes":[[{"id":1,"title":"a"}],[{"id":2,"episode_num":"4b"}]]}`, of(9, { seasonId: 1 })],
  ["a show: no episodes", "get_series_info", `{"info":{"cover":"c"},"episodes":[]}`, of(9)], ["a show: episodes null", "get_series_info", `{"info":{},"episodes":null}`, of(9)],
  ["a show: no info", "get_series_info", `{"episodes":{"1":[{"id":"5","info":{"duration":"1:2:3"}}]}}`, of(9)], ["a show: a season, no info", "get_series_info", `{"episodes":{"1":[{"id":"5","info":null}]}}`, of(9, { seasonId: 1 })],
  ["a show: an episode null", "get_series_info", `{"episodes":{"1":[null]}}`, of(9)], ["a show: a time that is a number", "get_series_info", `{"episodes":{"1":[{"id":1,"info":{"duration":5}}]}}`, of(9)],
  ["a show: a plot that is a number", "get_series_info", `{"info":{"plot":5},"episodes":{"1":[]}}`, of(9)], ["a show: a plot that is a number, no season", "get_series_info", `{"info":{"plot":5},"episodes":{}}`, of(9)], ["a show: seasons only", "get_series_info", `{"seasons":[{"season_number":1}]}`, of(9)],
  ["shows: a plot that is a number", "get_series", `[{"series_id":1,"name":"a"},{"series_id":2,"name":"b","plot":5}]`, all()],
];
for (const [name, action, body, args] of shapes) add(`shape: ${name}`, [s(0, action.startsWith("get_series") ? "series" : "movies", args)], usual(by(action, { body })));
const listings: [string, string][] = [
  ["none", `{}`], ["the account has ended", `{"user_info":{"auth":0,"status":"Expired"}}`], ["a list", `[{"title":"QUJD","start_timestamp":5}]`], ["null among them", `[null]`], ["a page", `<html>`], ["null", `null`], ["listings an object", `{"epg_listings":{"1":{}}}`],
  ["titles", `[{"title":"AAAA"},{"title":"ABC="},{"title":"QUI="},{"title":"QUI"},{"title":"8J+YgA=="},{"title":"//8="},{"title":"CgkN"},{"title":123},{"title":null},{"title":"QUJD\\nQUJD"},{"title":"news"},{"title":"77+/"},{"title":"DQ=="}]`],
  ["times", `[{"start":"0001-01-01 00:00:00","end":"0000-00-00 00:00:00"},{"start":"2027-02-30 00:00:00","end":""},{"start":"1969-12-31 23:59:59","end":"2027-01-15\\t08:00:00"},{"start_timestamp":"x","stop_timestamp":false,"end":"2027-01-15T08:00:00Z"},{"start":"never","end":"2027-01-15"}]`],
  ["a start that is a number", `[{"start":20270115}]`],
];
for (const [name, body] of listings) add(`guide: ${name}`, [s(0, "epg", { id: "71" })], usual(by("get_short_epg", { body })));
for (const [name, body] of [["auth 0", `{"user_info":{"auth":0}}`], ["auth as text", `{"user_info":{"auth":"1"}}`], ["nobody", `{}`], ["null", `null`], ["a page", `x`]]) add(`token: ${name}`, [s(0, "token")], usual(always({ body })));
for (const [name, body] of [["an object", `{"user_info":{"auth":0}}`], ["null", `[null]`], ["empty", `[]`], ["a number among them", `[5]`]]) add(`groups: ${name}`, [s(0, "channel_groups"), s(0, "movie_groups"), s(0, "series_groups"), s(0, "channels")], usual(always({ body })));

// Another profile's ids are in their own range.
const SPAN = 2 ** 48, own = (n: number) => 2 * SPAN + n;
const second: [string, any?][] = [
  ["channels"], ["channel_groups"], ["movie_groups"], ["series_groups"], ["epg", { id: String(own(71)) }],
  ["movies", all({ category: String(own(12)) })], ["movies", of(own(501))], ["movies", of(String(own(501)))], ["movies", of(own(9), { episodeId: String(own(9002)) })],
  ["series", all({ category: own(21) })], ["series", of(own(9))], ["series", of(String(own(9)), { seasonId: 1 })], ["series", of(String(own(9)), { seasonId: String(own(1)) })],
  ["movie_link", { id: own(501), series: "0" }], ["series_link", { id: String(own(9001)), series: String(own(9)) }],
];
second.forEach(([op, args], i) => add(`second profile: ${op} ${i}`, [s(0, op, args)], usual(), { slot: 2 }));

// ---- where Rust does better ------------------------------------------------------------------
/** By hand, as in gen-provider-stalker.ts: `asks`: [when, which of Node's requests, whose answer it gets
 *  when not that one's: [sequence, request]]; `ends`: what is otherwise, `ok` as [sequence, step]. */
interface Better { why: string; asks: [number, number, [string, number]?][]; ends: Record<number, any>; metrics?: any[]; outbound?: Record<string, number> }
const better: Record<string, Better> = {
  "an answer that is not about a title is asked for again": {
    why: "an answer that is not about a title is not kept, for its links neither; Node keeps it when a link was asked for", asks: [[0, 0], [100, 1], [200, 2]],
    ends: { 1: { at: 140 }, 2: { at: 240, failed: undefined, ok: ["asked for movies 28", 0] }, 3: { at: 300, failed: undefined, ok: ["asked for movies 28", 0] }, 4: { at: 400 } },
  },
};

/** One request on a real socket: how the client writes it. */
async function onTheWire(make: () => any, config: any): Promise<any> {
  let seen: any;
  const server = http.createServer((req, res) => {
    const headers: [string, string][] = [];
    for (let i = 0; i < req.rawHeaders.length; i += 2) headers.push([req.rawHeaders[i], req.rawHeaders[i + 1].replace(/:\d+$/, ":8080")]);
    seen = { line: `${req.method} ${req.url} HTTP/${req.httpVersion}`, headers };
    res.end("[]");
  });
  await new Promise<void>((r) => server.listen(0, "127.0.0.1", r));
  Object.assign(config, { hostname: "127.0.0.1", port: (server.address() as any).port });
  await make().getEPG("71");
  server.close();
  return seen;
}

async function main() {
  // The copy the client has: it is loaded as CommonJS, an import here would give another.
  const axios = createRequire(import.meta.url)("axios");
  const { initDB } = await import("@/db");
  await initDB();
  const { initialConfig } = await import("@/config/server");
  const { XtreamClient } = await import("@/providers/xtream-client");
  const { scopeProvider } = await import("@/providers/profileIds");
  const { inBackground, portalPaceState, resetPortalPaceForTests } = await import("@/services/portalPace");
  const { countAxios, outboundStats } = await import("@/services/outboundTraffic");
  const { requestMetrics } = await import("@/services/RequestMetrics");
  const { isProviderDown } = await import("@/streaming/providerDown");
  const usualProfile = { ...initialConfig, hostname: "tv.invalid", port: 80, https: false, username: "ann", password: "word", providerType: "xtream" as const };
  Object.assign(initialConfig, usualProfile);
  const wire = await onTheWire(() => new XtreamClient(), initialConfig);
  countAxios(axios);
  const metrics = meter(requestMetrics);
  const provider = standIn(axios, axios.AxiosError, axios);
  await settle();
  ourClock();
  const out: any[] = [];
  const names = new Set<string>();
  for (const sequence of sequences) {
    if (names.has(sequence.name)) throw new Error(`twice: ${sequence.name}`);
    names.add(sequence.name);
    const begun = clock.begin();
    metrics.length = 0;
    resetPortalPaceForTests();
    Object.assign(initialConfig, usualProfile, sequence.profile);
    const asks = provider.answer(sequence.portal ?? usual());
    const p: any = scopeProvider(new XtreamClient(), sequence.slot ?? 0);
    const before: any = outboundStats().thisHour;
    const linkArgs = ({ series, id, download, cmd }: any) => ({ series, id: Number(id), download: Number(download ?? 0), cmd: cmd || undefined });
    const run = async (op: string, a: any = {}): Promise<unknown> => {
      switch (op) {
        case "channel_groups": return p.getChannelGroups();
        case "channels": return p.getChannels();
        case "movie_groups": return p.getMoviesGroups();
        case "series_groups": return p.getSeriesGroups();
        case "channel_link": return p.getChannelLink(a.cmd, a.start, a.end);
        case "vod_link": return p.getVodLinkByCmd(a.cmd);
        case "epg": return p.getEPG(a.id, a.date);
        case "movies": return p.getMovies(a);
        case "series": return p.getSeries(a);
        case "movie_link": return p.getMovieLink(linkArgs(a));
        case "series_link": return p.getSeriesLink(linkArgs(a));
        case "token": return p.getToken(false);
        case "clear": p.clearCache(); return null;
        case "idle": return p.isIdle(a.ms);
        default: throw new Error(op);
      }
    };
    const ends = await play(sequence.name, sequence.steps, (step) => (step.bg ? inBackground(() => run(step.op, step.args)) : run(step.op, step.args)), isProviderDown);
    const after = outboundStats().thisHour;
    for (const ask of asks) { if (ask.as) throw new Error("a token?"); delete ask.as; }
    out.push({
      name: sequence.name, begun, ...(sequence.profile ? { profile: sequence.profile } : {}), ...(sequence.slot ? { slot: sequence.slot } : {}),
      steps: sequence.steps, asks, ends, metrics: metrics.told(),
      outbound: Object.fromEntries(Object.entries(after).map(([k, n]) => [k, n - (before[k] ?? 0)]).filter(([, n]) => n).sort(([a], [b]) => (a < b ? -1 : 1))),
      pace: portalPaceState().map((x) => [x.gapMs, x.pausedForMs, x.strikes]),
    });
  }
  if (!out.every((c) => c.asks.length || c.steps.every((x: Step) => /_link$/.test(x.op)))) throw new Error("the stand-in was not asked");
  const texts = readTexts(out, (to) => to);
  const named = (name: string) => out.find((c) => c.name === name) ?? (() => { throw new Error(`no such sequence: ${name}`); })();
  for (const [name, { asks, ends, ...rest }] of Object.entries(better)) {
    const one = named(name);
    one.rust = {
      ...rest,
      asks: asks.map(([at, which, reply]) => ({ ...(reply ? named(reply[0]).asks[reply[1]] : one.asks[which]), at, to: one.asks[which].to })),
      ends: one.ends.map((end: any, i: number) => ({ ...end, ...ends[i], ...(Array.isArray(ends[i]?.ok) ? { ok: named(ends[i].ok[0]).ends[ends[i].ok[1]].ok } : {}) })),
    };
  }
  const file = path.join(here, "provider-xtream.json");
  fs.writeFileSync(file, `{"wire":${JSON.stringify(wire)},\n"texts":[\n${texts.map((t) => JSON.stringify(t)).join(",\n")}\n],\n"sequences":[\n${out.map((c) => JSON.stringify(c)).join(",\n")}\n]}\n`);
  console.log(`${out.length} sequences, ${out.reduce((n, c) => n + c.asks.length, 0)} requests, ${Math.round(fs.statSync(file).size / 1024)} KB`);
  process.exit(0);
}
void main().catch((e) => { console.error(e); process.exit(1); });
