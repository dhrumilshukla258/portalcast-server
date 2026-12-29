// Writes rust/tests/cases/provider-stalker.json: what the Stalker client asks a portal, in order and to
// the millisecond, and what it makes of the answers, for rust/crates/provider/src/provider_stalker.rs.
//
// The REAL client (providers/stalker.ts, profileIds.ts, portalPace.ts, cmdPlayer.ts, the retries of
// httpClient.ts) runs against a stand-in portal in this process: axios's adapter is replaced, so nothing
// leaves it, and the clock is ours: a pause of half an hour takes no time. How a request looks on the
// wire is gen-provider-wire.ts's.
//
// A sequence: `profile` (more than the usual one), `row` (the token stored before), `knobs` (settings),
// `steps` ({at, op, args, bg}), then what happened: `asks` ({at, to, as: the token sent, and the
// answer given}), `ends` (per step: {at, ok | down | failed}), `row_after`, `metrics`, `outbound`,
// `links`, `pace`. `ok` is the text providerDoor.ts would send. `to`, `body` and `ok` are places in `texts`.
// `rust`: where Rust does better than Node on purpose: why, and what it does instead, by hand (what is
// left out is as in Node). It is checked as strictly as the rest, but for the two that name a test.
// Run: node scripts/in-temp.mjs rust/tests/cases/gen-provider-stalker.ts
import fs from "fs";
import os from "os";
import path from "path";
import crypto from "crypto";
import { asksOf, clock, failures, meter, ourClock, play, readTexts, REFUSED, HTML, settle, standIn, START, type Asked, type Portal, type Reply, type Step } from "./provider-stand-in";

process.env.SQLITE_DB_PATH = fs.mkdtempSync(path.join(os.tmpdir(), "pc-gen-provider-stalker-"));
process.env.JWT_SECRET = crypto.randomBytes(24).toString("hex");
process.env.LOG_LEVEL = "silent";
for (const name of ["PROVIDER_TIMEOUT", "API_RETRIES", "API_TIMEOUT", "PORTAL_BACKGROUND_GAP_MS", "CB_FAILURE_THRESHOLD", "CB_FAILURE_WINDOW_MS", "CB_COOLDOWN_MS", "PORTALCAST_FRONT_TOKEN", "STALKER_HOST", "STALKER_PORT", "STALKER_PATH", "STALKER_MAC", "STALKER_STB"]) delete process.env[name];
const here = path.dirname(new URL(import.meta.url).pathname.replace(/^\/([A-Za-z]:)/, "$1"));

// ---- the stand-in portal ---------------------------------------------------------------------
const j = (value: unknown, more: Partial<Reply> = {}): Reply => ({ body: JSON.stringify(value), ...more });
const SESSIONS = ["first", "second", "third", "fourth", "fifth", "sixth"];

/** The usual portal: signs in, and gives every list and link something small. */
function usual(over: (a: Asked) => Reply | undefined = () => undefined): Portal {
  let sessions = 0;
  return (a) => {
    const own = over(a);
    if (own) return { after: 40, ...own };
    const { action, type } = a.q;
    const after = 40;
    if (action === "handshake") return j({ js: { token: `${SESSIONS[sessions++ % SESSIONS.length]} session`, random: `r${sessions}` } }, { after });
    if (action === "get_profile") return j({ js: { id: 77, status: 0, blocked: "0", expire_billing_date: "2027-03-01 00:00:00" } }, { after });
    if (action === "create_link") return j({ js: { id: "9", cmd: `ffmpeg http://cdn.invalid/${type}/${a.n}.ts`, load: 0 } }, { after });
    if (action === "get_genres" || action === "get_categories") return j({ js: [{ id: "*", title: "All" }, { id: "12", title: "News", censored: 0 }, { id: 13, title: "Sport" }] }, { after });
    if (action === "get_all_channels") return j({ js: { total_items: 2, data: [{ id: "71", name: "One", cmd: "ffrt http://localhost/ch/71_", tv_genre_id: "12" }, { id: 72, name: "Two", tv_genre_id: 13 }] } }, { after });
    if (action === "get_ordered_list") return j({ js: { total_items: "1", max_page_items: 14, data: [{ id: "5001", name: "A film", category_id: "12", series: [] }] } }, { after });
    if (action === "get_all_program_for_ch" || action === "get_epg") return j({ js: [{ id: "1", name: "Now", start_timestamp: "1800000000", stop_timestamp: 1800003600 }] }, { after });
    return j({ js: [] }, { after });
  };
}

// ---- sequences -------------------------------------------------------------------------------
interface Sequence { name: string; /** What noteSession wrote beside `row`, how long ago. */ noted?: { ago: number; device?: string }; profile?: Record<string, unknown>; slot?: number; row?: string; knobs?: Record<string, number>; portal?: Portal; steps: Step[] }
const s = (at: number, op: string, args: any = undefined, bg = false): Step => ({ at, op, ...(args === undefined ? {} : { args }), ...(bg ? { bg } : {}) });
const list = (page: number, more: any = {}) => ({ category: "12", page, ...more });
const film = (id: number, more: any = {}) => ({ series: "0", id, download: 0, ...more });
const ROW = "stored session";
const sequences: Sequence[] = [];
const add = (name: string, steps: Step[], portal?: Portal, more: Partial<Sequence> = {}) => sequences.push({ name, row: ROW, steps, portal, ...more });

// Every failure, for a list a page waits for, a link, and the background.
const isMain = (a: Asked) => !["handshake", "get_profile"].includes(a.q.action);
const first = (reply: Reply) => { let done = false; return (a: Asked) => (isMain(a) && !done ? ((done = true), reply) : undefined); };
const always = (reply: Reply) => (a: Asked) => (isMain(a) ? reply : undefined);
for (const [name, over] of failures(first, always)) {
  add(`a list: ${name}`, [s(0, "movies", list(1)), s(400_000, "movies", list(1))], usual(over()));
  add(`a link: ${name}`, [s(0, "movie_link", film(5)), s(400_000, "movie_link", film(5))], usual(over()));
  add(`in the background: ${name}`, [s(0, "movies", list(1), true), s(10, "movies", list(2), true)], usual(over()));
}

// Signing in.
const only = (action: string, ...replies: (Reply | undefined)[]) => { let n = 0; return (a: Asked) => (a.q.action === action ? replies[Math.min(n++, replies.length - 1)] : undefined); };
const signIns: [string, (a: Asked) => Reply | undefined][] = [
  ["as usual", () => undefined],
  ["no token in the answer", only("handshake", j({ js: { msg: "no" } }))],
  ["js is a list", only("handshake", j({ js: [] }))],
  ["a page", only("handshake", HTML)],
  ["nothing", only("handshake", { body: "" })],
  ["null", only("handshake", { body: "null" })],
  ["an empty token", only("handshake", j({ js: { token: "" } }))],
  ["a number as token", only("handshake", j({ js: { token: 123456, random: 9 } }))],
  ["no random", only("handshake", j({ js: { token: "plain session" } }))],
  ["random null", only("handshake", j({ js: { token: "plain session", random: null } }))],
  ["401", only("handshake", { status: 401, body: "" })],
  ["403 once", only("handshake", { status: 403, body: "" }, undefined)],
  ["429 once", only("handshake", { status: 429, body: "" }, undefined)],
  ["429 always", only("handshake", { status: 429, body: "", retry: "5" })],
  ["500", only("handshake", { status: 500, body: "" })],
  ["hung up once", only("handshake", { fail: "ECONNRESET" }, undefined)],
  ["no connection", only("handshake", { fail: "ECONNREFUSED" })],
  ["too slow", only("handshake", { after: 130_000 })],
  ["the profile: blocked", only("get_profile", j({ js: { id: 5, blocked: "1" } }))],
  ["the profile: blocked, a number", only("get_profile", j({ js: { id: 5, blocked: 1 } }))],
  ["the profile: wrong MAC", only("get_profile", j({ js: { status: 1, msg: "MAC mismatch" } }))],
  ["the profile: a second step", only("get_profile", j({ js: { id: "8", status: 2 } }), undefined)],
  ["the profile: a second step, twice", only("get_profile", j({ js: { id: "8", status: 2 } }))],
  ["the profile: status 2 as text", only("get_profile", j({ js: { uid: "31", status: "2" } }))],
  ["the profile: id 0, a uid", only("get_profile", j({ js: { id: 0, uid: 44 } }))],
  ["the profile: a list", only("get_profile", j({ js: [] }))],
  ["the profile: false", only("get_profile", j({ js: false }))],
  ["the profile: no js", only("get_profile", j({ text: "x" }))],
  ["the profile: a page", only("get_profile", HTML)],
  ["the profile: refused", only("get_profile", REFUSED)],
  ["the profile: 500 once", only("get_profile", { status: 500, body: "" }, undefined)],
  ["the profile: 429 once", only("get_profile", { status: 429, body: "" }, undefined)],
  ["the profile: hung up", only("get_profile", { fail: "ECONNRESET" })],
];
for (const [name, over] of signIns) add(`signing in: ${name}`, [s(0, "channel_groups"), s(200_000, "movie_link", film(5))], usual(over), { row: undefined });
add("the token stored before is used, no handshake", [s(0, "channels"), s(100, "channel_link", { cmd: "ffrt http://localhost/ch/71_" })]);
add("the stored token is an hour old here, then a handshake", [s(0, "movies", list(1)), s(3_600_000, "movies", list(2)), s(3_600_001, "movies", list(3)), s(3_700_000, "movies", list(4))]);
add("the token asked for", [s(0, "token", { refresh: false }), s(3_299_999, "token", { refresh: false }), s(3_300_000, "token", { refresh: false }), s(3_400_000, "token", { refresh: true })]);
add("renewed near its end by all who ask", [s(3_400_000, "token", { refresh: false }), s(3_400_000, "token", { refresh: false }), s(3_400_010, "movies", list(1)), s(3_400_020, "token", { refresh: true })]);
add("renewing fails, so a handshake", [s(3_400_000, "token", { refresh: false }), s(3_400_500, "movies", list(1))], usual(only("get_profile", { status: 500, body: "" }, undefined)));
add("a new token by hand", [s(0, "movies", list(1)), s(1000, "new_token"), s(2000, "movies", list(2))]);
add("a new token by hand, no portal", [s(0, "new_token"), s(50_000, "new_token")], usual((a) => (a.q.action === "handshake" ? { fail: "ECONNREFUSED" } : undefined)));
add("no stored token, many at once: one handshake", [1, 2, 3, 4, 5, 6, 7, 8].map((n) => s(0, "movies", list(n))), usual(), { row: undefined });
add("many refused together: one handshake", [1, 2, 3, 4, 5].map((n) => s(0, "movies", list(n))), usual((a) => (isMain(a) && a.as === ROW ? REFUSED : undefined)));
add("many refused together with 401: one handshake", [1, 2, 3, 4, 5].map((n) => s(0, "movie_link", film(n))), usual((a) => (isMain(a) && a.as === ROW ? { status: 401, body: "" } : undefined)));
add("refused while signing in: it waits for that", [s(0, "movies", list(1)), s(20, "movies", list(2)), s(60, "movies", list(3))], usual((a) => (isMain(a) && a.as === ROW ? REFUSED : undefined)));
add("many refused, and signing in fails: all fail", [1, 2, 3].map((n) => s(0, "movies", list(n))), usual((a) => (isMain(a) ? REFUSED : { fail: "ECONNREFUSED" })));
add("asked while signing in", [s(0, "token", { refresh: true }), s(10, "movies", list(1)), s(90, "movie_link", film(4))]);

// Sharing and what is kept.
add("the same list at once: one request", [s(0, "movies", list(1)), s(0, "movies", list(1)), s(20, "movies", { page: "1", category: 12 }), s(60, "movies", list(1))]);
add("the same link at once: one request, then a new one", [s(0, "movie_link", film(4)), s(0, "movie_link", film(4)), s(39, "movie_link", { series: 0, id: "4" }), s(50, "movie_link", film(4))]);
add("another title is another request", [s(0, "movie_link", film(4)), s(0, "movie_link", film(5)), s(0, "series_link", film(4)), s(0, "movie_link", film(4, { cmd: "x" }))]);
add("who shares a request shares its failure", [s(0, "movie_link", film(4)), s(5, "movie_link", film(4)), s(100, "movie_link", film(4))], usual(first({ status: 500, body: "" })));
add("lists of titles for ten minutes", [s(0, "movies", list(1)), s(600_039, "movies", list(1)), s(600_040, "movies", list(1)), s(600_041, "movies", list(1))]);
add("categories and channels for six hours", [s(0, "channel_groups"), s(0, "channels"), s(0, "movie_groups"), s(0, "series_groups"), s(21_600_000, "channels"), s(21_600_041, "channel_groups"), s(21_700_000, "channels")]);
add("a guide for ten minutes", [s(0, "epg", { id: "71" }), s(1000, "epg", { id: "71" }), s(700_000, "epg", { id: "71" })]);
for (const [name, body] of [["a page", HTML.body], ["nothing", ""], ["null", "null"], ["false", `{"js":false}`], ["an object without a list", `{"js":{"msg":"x"}}`]] as [string, string][]) {
  add(`${name} instead of a list: not every page view asks`, [0, 30_000, 60_000].flatMap((at) => [s(at, "channel_groups"), s(at, "movies", list(1))]), usual(always({ body })));
}
add("a page instead of a list is kept too", [s(0, "channel_groups"), s(1_000_000, "channel_groups")], usual(first(HTML)));
add("everything forgotten, the token kept", [s(0, "channels"), s(1000, "clear"), s(1001, "channels")]);
add("forgotten: the token's hour starts again", [s(0, "movies", list(1)), s(3_000_000, "clear"), s(5_000_000, "movies", list(1)), s(7_000_000, "movies", list(1))]);
add("forgotten while asking: it is asked again", [s(0, "channels"), s(10, "clear"), s(11, "channels"), s(100, "channels")]);
add("idle or not", [s(0, "idle", { ms: 30_000 }), s(0, "movies", list(1)), s(10, "idle", { ms: 0 }), s(100, "idle", { ms: 30_000 }), s(30_000, "idle", { ms: 30_000 }), s(30_001, "idle", { ms: 30_000 })]);

// Five at once, and slowness.
const slow = (ms: number) => usual((a) => (isMain(a) ? j({ js: [a.n] }, { after: ms }) : undefined));
add("five at once, the others wait their turn", Array.from({ length: 12 }, (_, i) => s(i, "movies", list(i + 1))), slow(1000));
add("a slow portal: a link waits behind five lists", [1, 2, 3, 4, 5].map((n) => s(0, "movies", list(n))).concat(s(5, "movie_link", film(1))), slow(30_000));
add("signing in does not wait for the five", [1, 2, 3, 4, 5].map((n) => s(0, "movies", list(n))).concat(s(5, "token", { refresh: true }), s(6, "expiry")), slow(20_000));
add("a 429 waits in its place", [1, 2, 3, 4, 5, 6].map((n) => s(0, "movies", list(n))), usual((a) => (a.q.p && a.same === 0 && Number(a.q.p) < 6 ? { status: 429, body: "" } : undefined)));
add("a time limit of 5 s", [s(0, "movies", list(1)), s(0, "movie_link", film(1))], slow(5001), { knobs: { providerTimeoutMs: 5000 } });
add("no retries: one all the same", [s(0, "movies", list(1))], usual(always({ fail: "ECONNRESET" })), { knobs: { apiRetries: 0 } });
add("one retry", [s(0, "movies", list(1))], usual(always({ fail: "ECONNRESET" })), { knobs: { apiRetries: 1 } });
add("five retries", [s(0, "movies", list(1))], usual(always({ fail: "ECONNRESET" })), { knobs: { apiRetries: 5 } });

// The background.
const pages = (n: number, from = 1, at = 0) => Array.from({ length: n }, (_, i) => s(at, "movies", list(from + i), true));
add("the background: one at a time, a second between", pages(6));
add("the background with another pause", pages(5), usual(), { knobs: { portalBackgroundGapMs: 3000 } });
add("the background without a pause", pages(5), usual(), { knobs: { portalBackgroundGapMs: 0 } });
add("what a person waits for passes the background", [...pages(5), s(50, "movie_link", film(1)), s(60, "movies", list(50)), s(1100, "channels")]);
add("a person joins what the background asks", [...pages(3), s(500, "movies", list(3))]);
const nth = (which: number[], reply: Reply) => { let n = 0; return (a: Asked) => (isMain(a) && which.includes(n++) ? reply : undefined); };
add("the background: 429 with a time", pages(4), usual(nth([1], { status: 429, body: "", retry: "7" })));
add("the background: 429 with a fraction", pages(3), usual(nth([1], { status: 429, body: "", retry: "0.25" })));
add("the background: 429 with a date", pages(3), usual(nth([1], { status: 429, body: "", retry: new Date(START + 95_000).toUTCString() })));
add("the background: 429 with a date that is past", pages(3), usual(nth([1], { status: 429, body: "", retry: new Date(START - 95_000).toUTCString() })));
add("the background: 429 with nonsense", pages(3), usual(nth([1], { status: 429, body: "", retry: "soon" })));
add("the background: 429 for a day is half an hour", pages(3), usual(nth([1], { status: 429, body: "", retry: "86400" })));
add("the background: 429 again and again", pages(3), usual(nth([1, 2, 3], { status: 429, body: "" })));
add("the background: six times 429 is enough", pages(2), usual(nth([0, 1, 2, 3, 4, 5], { status: 429, body: "", retry: "1" })));
add("a person's 429 pauses the background", [s(0, "movie_link", film(1)), ...pages(3, 1, 200_000)], usual((a) => (a.q.action === "create_link" ? { status: 429, body: "", retry: "300" } : undefined)));
add("a burst of 429 is one strike", [1, 2, 3, 4].map((n) => s(0, "movie_link", film(n))).concat(pages(2, 1, 100_000)), usual((a) => (a.q.action === "create_link" ? { status: 429, body: "" } : undefined)));
add("the pause widens and narrows again", pages(230), usual(nth([0], { status: 429, body: "", retry: "2" })), { knobs: { portalBackgroundGapMs: 1000 } });
add("the background goes on after a failure", pages(4), usual(nth([1], { status: 500, body: "" })));
add("the background is refused, signs in, goes on", pages(3), usual((a) => (isMain(a) && a.as === ROW ? REFUSED : undefined)));
add("the background hangs up: tried again in its turn", pages(3), usual(nth([1, 2], { fail: "ECONNRESET" })));

// The breaker.
const links = (n: number, at: number, step = 100) => Array.from({ length: n }, (_, i) => s(at + i * step, "movie_link", film(100 + i)));
const bad = always({ status: 500, body: "" });
add("five failures open it, half a minute later one may try", [...links(7, 0), s(31_000, "movie_link", film(1)), s(31_100, "movie_link", film(2))], usual(bad));
add("it closes with an answer", [...links(6, 0), s(40_000, "movie_link", film(1)), s(40_100, "movie_link", film(2))], usual((a) => (a.at < 30_000 ? bad(a) : undefined)));
add("failures far apart do not open it", links(8, 0, 61_000), usual(bad));
add("an answer between starts the count again", links(9, 0), usual((a) => (isMain(a) && a.n % 4 !== 3 ? { status: 500, body: "" } : undefined)));
add("refusals do not open it", links(4, 0, 1000).concat(links(3, 10_000, 1000)), usual(always({ status: 401, body: "" })));
add("the message that refuses twice does count", links(7, 0, 1000), usual(always(REFUSED)));
add("429 does not open it", links(6, 0, 200_000), usual(always({ status: 429, body: "" })));
add("signing in failing does not open it", links(7, 0, 10_000), usual(only("handshake", { status: 500, body: "" })), { row: undefined });
add("open: what is kept still answers", [s(0, "movies", list(1)), ...links(5, 1000), s(2000, "movies", list(1)), s(2000, "movies", list(2))], usual((a) => (a.q.action === "create_link" ? { status: 500, body: "" } : undefined)));
add("open for the background too", [...links(5, 0), ...pages(2, 1, 1000)], usual(bad));
add("two failures open it, a second closes it", [...links(3, 0), s(1200, "movie_link", film(1)), s(1300, "movie_link", film(2)), s(1400, "movie_link", film(3))], usual(bad), { knobs: { cbFailureThreshold: 2, cbCooldownMs: 1000, cbFailureWindowMs: 1000 } });

// Every operation, and what it is asked with.
const ops: [string, any?][] = [
  ["channel_groups"], ["channels"], ["movie_groups"], ["series_groups"],
  ["channel_link", { cmd: "ffrt http://localhost/ch/71_" }], ["channel_link", { cmd: "ffmpeg http://h.invalid/a b?x=1&y=é,$:~'()*!", start: 1_799_990_000, end: 1_799_993_600 }], ["channel_link", { cmd: "c", start: 0, end: 5 }],
  ["epg", { id: "71" }], ["epg", { id: "71", date: "2027-01-15" }], ["epg", { id: "71", date: "" }],
  ["movies", {}], ["movies", { category: "*", page: 3, sort: "name" }], ["movies", { category: "12", page: 1, search: "Das Boot é&=+/ 100%" }], ["movies", { category: "*", page: 1, movieId: 5001 }],
  ["movies", { category: "*", page: 1, movieId: "5001", seasonId: "5001:2", episodeId: "9" }], ["movies", { category: null, page: null, movieId: null, sort: "", search: null }], ["movies", { category: 0, page: "x", sort: 0, search: 0 }],
  ["movies", { category: "12", page: 1, disableProfile: true, token: "x" }],
  ["series", {}], ["series", { category: "13", page: 2, movieId: 9, seasonId: 1, episodeId: 3, sort: "name", search: "q" }],
  ["movie_link", { series: "", id: 5 }], ["movie_link", { series: "3", id: "5", download: "1" }], ["movie_link", { series: "1:2", id: "x" }], ["movie_link", { id: 5, series: null, download: null }], ["movie_link", { id: 5 }], ["movie_link", { series: " 7 ", id: 5, cmd: "/media/file_77.mpg" }], ["movie_link", { series: "0", id: 5, cmd: "" }],
  ["series_link", { series: "", id: 5 }], ["series_link", { series: "3", id: "5", download: 1 }], ["series_link", { series: 4, id: 5, cmd: "eyJ0" }], ["series_link", { id: 5 }],
  ["vod_link", { cmd: "/media/7.mpg" }], ["vod_link", { cmd: "/media/7.mpg", series: 3 }],
  ["expiry"], ["token", { refresh: false }],
];
ops.forEach(([op, args], i) => add(`asked for ${op} ${i}`, [s(0, op, args)]));
ops.forEach(([op, args], i) => { if (["movie_link", "series_link", "vod_link", "channels"].includes(op) && i % 2) add(`at the root, asked for ${op} ${i}`, [s(0, op, args)], usual(), { profile: { contextPath: "", port: "8080" } }); });
add("a device with ids", [s(0, "channels"), s(100, "expiry")], usual(), { row: undefined, profile: { deviceId1: "AB12", deviceId2: "", serialNumber: "SN 7", stbType: "" } });

// Shapes a portal gives.
const shapes: [string, string][] = [
  ["numbers as text, text as numbers", `{"js":{"total_items":"2","data":[{"id":5,"rating":7.50,"year":"2001"},{"id":"6","rating":"7.5","n":1e3,"m":-0,"big":12345678901234567890}]}}`],
  ["a list as an object", `{"js":{"data":{"7":{"id":"7"},"3":{"id":"3"},"x":1}}}`],
  ["js as an object of numbers", `{"js":{"12":{"id":"12"},"2":{"id":"2"}},"text":"generated in: 0.01s"}`],
  ["escapes as PHP writes them", `{"js":[{"id":"1","title":"Caf\\u00e9 \\/ Bar \\ud83d\\ude00 \\ud83d","t":"\\u001f\\b\\u0008"}]}`],
  ["a key twice", `{"js":[{"id":"1","title":"a","id":"2"}],"js":[{"title":"b","id":"3"}]}`],
  ["an empty list", `{"js":[]}`], ["empty data", `{"js":{"data":[],"total_items":0}}`], ["js false", `{"js":false}`], ["js null", `{"js":null}`], ["js a text", `{"js":"x"}`], ["a bare list", `[{"id":"1"}]`], ["a number", `17`],
  ["entries that are none", `{"js":{"data":[null,1,"12",[{"id":"12"}],{"id":null,"category_id":0,"tv_genre_id":"007"},{"id":"1.5"},{"id":1.5},{"id":-4},{"id":true}]}}`],
  ["space around", ` \n{ "js" : [ { "id" : "4" , "a" : { "id" : "4" } } ] }\t`], ["cut in the middle", `{"js":[{"id":"1"},`], ["a warning before it", `<b>Warning</b>: x in /a.php\n{"js":[]}`], ["two answers", `{"js":[]}{"js":[]}`], ["1,2", `1,2`],
];
for (const [name, body] of shapes) {
  for (const slot of [0, 3]) {
    add(`shape: ${name}${slot ? ", second profile" : ""}`, [s(0, "movies", list(1)), s(0, "series_groups"), s(0, "channel_groups"), s(0, "series", list(1))], usual((a) => (isMain(a) ? { body } : undefined)), { slot });
  }
}

// A profile that is not the first: its ids are in its own range.
const SPAN = 2 ** 48;
const slotCases: [string, any?][] = [
  ["channels"], ["channel_groups"], ["movie_groups"], ["series_groups"],
  ["movies", { category: String(2 * SPAN + 12), page: 1 }], ["movies", { category: 2 * SPAN + 12, page: 1, movieId: 2 * SPAN + 5001, seasonId: String(2 * SPAN + 5), episodeId: "5:2" }],
  ["movies", { category: "12", page: 1, movieId: 3 * SPAN + 5 }], ["movies", { category: "*", page: 1, movieId: 0 }],
  ["series", { category: String(2 * SPAN + 12), page: 1, movieId: String(2 * SPAN + 9) }],
  ["movie_link", { series: String(2 * SPAN + 2), id: String(2 * SPAN + 5) }], ["movie_link", { series: "0", id: 5 }], ["series_link", { series: 2 * SPAN + 2, id: 2 * SPAN + 5 }],
  ["epg", { id: String(2 * SPAN + 71) }], ["expiry"],
];
slotCases.forEach(([op, args], i) => add(`second profile: ${op} ${i}`, [s(0, op, args)], usual(), { slot: 2 }));

// When the subscription ends.
for (const [name, reply] of [["a date", undefined], ["none", j({ js: { id: 1 } })], ["empty", j({ js: { expire_billing_date: "" } })], ["a number", j({ js: { expire_billing_date: 1830000000 } })], ["a page", HTML], ["500", { status: 500, body: "" }], ["429 once", { status: 429, body: "" }], ["no connection", { fail: "ECONNREFUSED" }]] as [string, Reply | undefined][]) {
  add(`expiry: ${name}`, [s(0, "expiry")], usual(name === "429 once" ? only("get_profile", reply, undefined) : only("get_profile", reply)));
}
add("expiry without a session", [s(0, "expiry")], usual(), { row: undefined });
add("expiry, and no session to have", [s(0, "expiry")], usual(only("handshake", { status: 500, body: "" })), { row: undefined });

// A live link as the live route wants it (cmdPlayer.ts).
const CH = "ffrt http://localhost/ch/71_";
const link = (cmd: unknown) => j({ js: { cmd } });
add("a live address", [s(0, "play", { cmd: CH })]);
add("a live address: two at once, one request", [s(0, "play", { cmd: CH }), s(10, "play", { cmd: CH }), s(100, "play", { cmd: CH })]);
add("a live address: another time of the same channel", [s(0, "play", { cmd: CH }), s(0, "play", { cmd: CH, start: 100, end: 200 }), s(0, "play", { cmd: CH, start: 100, end: 300 })]);
add("a live address at the third try", [s(0, "play", { cmd: CH })], usual(only("create_link", link(""), j({ js: [] }), link("http://cdn.invalid/3.ts"))));
add("a live address: none in ten tries", [s(0, "play", { cmd: CH }), s(3000, "play", { cmd: CH }), s(60_000, "play", { cmd: CH })], usual(only("create_link", j({ js: { error: "nothing_to_play", cmd: "" } }))));
add("a live address: failures, then one", [s(0, "play", { cmd: CH })], usual(only("create_link", { status: 500, body: "" }, HTML, { body: "" }, link("http://cdn.invalid/4.ts"))));
add("a live address: a number is none", [s(0, "play", { cmd: CH })], usual(only("create_link", link(5))));
add("a live address: no portal", [s(0, "play", { cmd: CH })], usual(always({ fail: "ECONNREFUSED" })));
add("a live address: refused, one handshake", [s(0, "play", { cmd: CH }), s(0, "play", { cmd: "ffrt http://localhost/ch/72_" })], usual((a) => (isMain(a) && a.as === ROW ? REFUSED : undefined)));

// Another profile, while nothing is asked: the stored token goes along, is refused, one handshake.
const OTHER = { hostname: "other.invalid", port: 8080, contextPath: "c", mac: "00:1A:79:00:00:02" };
add("another profile", [s(0, "channels"), s(1000, "switch", { slot: 1, profile: OTHER }), s(1100, "channels"), s(1200, "movies", list(1))], usual((a) => (isMain(a) && a.to.includes("other.invalid") && a.as === ROW ? REFUSED : undefined)));
add("another profile is not slowed by the first one's 429", [...pages(2), s(5000, "switch", { slot: 1, profile: OTHER }), ...pages(2, 1, 6000)], usual((a) => (!isMain(a) ? undefined : a.to.includes("portal.invalid") ? { status: 429, body: "", retry: "900" } : a.as === ROW ? REFUSED : undefined)), { knobs: { portalBackgroundGapMs: 1000 } });

// The brake on signing in, and refusals that a new session does not help.
const taps = (n: number, at: number, step: number) => Array.from({ length: n }, (_, i) => s(at + i * step, "movie_link", film(100 + i)));
const guideOf = (n: number, at = 0) => Array.from({ length: n }, (_, i) => s(at, "epg", { id: String(i + 1) }, true));
const MIN = 60_000;
const blocked = only("get_profile", j({ js: { id: 1, blocked: "1" } }));
add("a blocked account while the guide is fetched", [...guideOf(20), s(29 * MIN, "movie_link", film(1)), s(31 * MIN, "movie_link", film(1))], usual(blocked), { row: undefined });
add("signing in refused: the wait doubles", [0, 29, 31, 90, 92, 210, 212, 450, 452, 930, 935, 1900, 1950, 3700, 3760].map((at) => s(at * 1000, "movie_link", film(1))), usual(only("handshake", j({ js: [] }))), { row: undefined });
add("signing in refused, then not: the wait is over", [0, 31, 40, 3700].map((at) => s(at * 1000, "movie_link", film(1))), usual(only("handshake", { status: 403, body: "" }, undefined)), { row: undefined });
add("no portal: two minutes are the most", Array.from({ length: 6 }, (_, i) => s(i * 128_000, "movie_link", film(1))), usual((a) => (a.q.action === "handshake" ? { fail: "ETIMEDOUT" } : undefined)), { row: undefined });
add("an admin's new token does not wait", [s(0, "movie_link", film(1)), s(1000, "new_token"), s(2000, "movie_link", film(1)), s(3000, "clear"), s(4000, "movie_link", film(1))], usual(only("handshake", { status: 403, body: "" })), { row: undefined });
add("the profile call fails twice, then not: one handshake", [s(0, "movie_link", film(1)), s(31_000, "movie_link", film(1)), s(92_000, "movie_link", film(1))], usual(only("get_profile", { status: 502, body: "" }, { status: 503, body: "" }, undefined)), { row: undefined });
add("one title is always refused, the others are not", [...taps(8, 0, 1000), s(9000, "movies", list(1)), s(400_000, "movie_link", film(100))], usual((a) => (a.q.action === "create_link" ? { status: 403, body: "" } : undefined)));
add("one title is always refused, with a message", [...taps(8, 0, 1000), s(9000, "movies", list(1))], usual((a) => (a.q.action === "create_link" ? REFUSED : undefined)));
add("a live address that is refused", [s(0, "play", { cmd: CH }), s(5000, "play", { cmd: CH })], usual((a) => (a.q.action === "create_link" ? { status: 403, body: "" } : undefined)));
add("refused in a session that is not new", [s(0, "movie_link", film(1)), s(6 * MIN, "movie_link", film(2)), s(6 * MIN, "movie_link", film(3))], usual((a) => (a.q.action === "create_link" && a.at === 6 * MIN ? { status: 401, body: "" } : undefined)), { row: undefined });
add("the portal gives the same token each time", [1, 2, 3].map((n) => s(6 * MIN, "movie_link", film(n))).concat(s(0, "movie_link", film(9))), usual((a) => (a.q.action === "handshake" ? j({ js: { token: "same session" } }) : a.q.action === "create_link" && a.at === 6 * MIN ? { status: 401, body: "" } : undefined)), { row: undefined });
add("a person's 429: a short wait asked for", [s(0, "movie_link", film(1)), s(2000, "movie_link", film(2)), s(9000, "movies", list(1))], usual(only("create_link", { status: 429, body: "", retry: "5" }, undefined)));
add("a person's 429: a long wait asked for", [s(0, "movie_link", film(1)), s(2000, "movie_link", film(2)), s(3000, "play", { cmd: CH }), s(280_000, "movie_link", film(3))], usual(only("create_link", { status: 429, body: "", retry: "300" }, undefined)));
for (const [name, retry] of [["ten minutes", "600"], ["a day", "86400"]]) {
  add(`the portal asked for ${name}: an admin's action does not lift it`, [s(0, "movie_link", film(1)), s(1000, "clear"), s(2000, "movie_link", film(2)), s(3000, "new_token"), s(4000, "movie_link", film(3)), s(5000, "movies", list(1), true), s(1_900_000, "movie_link", film(4))], usual(only("create_link", { status: 429, body: "", retry }, undefined)));
}
add("a long wait asked for, and no session", [s(0, "movie_link", film(1)), s(2000, "movie_link", film(2)), s(100_000, "movie_link", film(3)), s(401_000, "movie_link", film(4))], usual(only("handshake", { status: 429, body: "", retry: "400" }, undefined)), { row: undefined });
// A portal that comes back: nobody is kept out for long.
const during = (from: number, to: number, reply: Reply) => (a: Asked) => (a.at >= from && a.at < to ? reply : undefined);
const evening = (ms: number, step: number) => Array.from({ length: Math.floor(ms / step) + 1 }, (_, i) => s(i * step, "movie_link", film(100 + i)));
const [HOUR_AWAY, BOOTED] = [61 * MIN, 63 * MIN];
for (const [name, booting] of [["502", { status: 502, body: "" }], ["a maintenance page", HTML]] as [string, Reply][]) {
  add(`an hour away, then ${name} for two minutes, then back`, evening(68 * MIN, 20_000), usual((a) => during(60_000, HOUR_AWAY, { fail: "ECONNREFUSED" })(a) ?? during(HOUR_AWAY, BOOTED, booting)(a)), { row: undefined });
}
add("back after an hour, and it has forgotten the token of the unfinished sign-in", [0, 61, 122].map((at) => s(at * 1000, "movie_link", film(1))), usual((a) => (a.q.action === "get_profile" && a.at < 60_000 ? { status: 503, body: "" } : a.q.action === "get_profile" && a.as === "first session" ? REFUSED : undefined)), { row: undefined });
const WRONG = "00:1A:79:00:00:0F", RIGHT = { mac: "00:1A:79:00:00:01" };
for (const [name, at] of [["while the handshake is under way", 20], ["while the profile is asked for", 60], ["after it was refused", 5000]] as [string, number][]) {
  add(`a wrong MAC corrected ${name}`, [s(0, "movie_link", film(1)), s(at, "switch", { slot: 0, profile: RIGHT }), s(at + 5, "movie_link", film(2)), s(at + 200, "movie_link", film(3))], usual((a) => (a.q.action === "get_profile" && a.q.mac === WRONG ? j({ js: { status: 1, blocked: "1" } }) : undefined)), { row: undefined, profile: { mac: WRONG } });
}
add("refused after an hour, and the portal goes away: the old session is kept", [s(0, "movie_link", film(1)), s(10 * MIN, "movie_link", film(2)), s(10 * MIN + 10_000, "movie_link", film(3))], usual((a) => (a.q.action === "create_link" && a.at === 10 * MIN ? { status: 403, body: "" } : a.at > 10 * MIN && a.q.action === "handshake" ? { status: 502, body: "" } : undefined)), { row: undefined });
add("a live address: one 5xx is tried again", [s(0, "play", { cmd: CH }), s(5000, "play", { cmd: CH })], usual(only("create_link", { status: 502, body: "" }, link("http://cdn.invalid/2.ts"), { status: 502, body: "" }, { status: 503, body: "" })));
add("forbidden titles for an hour, then another device takes the session", [...taps(30, 0, 10_000), s(3_900_000, "movies", list(1)), s(3_931_000, "movie_link", film(1)), s(3_932_000, "movie_link", film(2))], usual((a) => (a.q.action === "create_link" && (a.at < 400_000 || (a.at > 3_930_000 && a.at < 3_932_020)) ? { status: 403, body: "" } : undefined)), { row: undefined });
// A session another device took refuses every question; a forbidden one only itself.
const taken = (after: number, back = 0): Portal => { let ours = 0; return usual((a) => { if (a.q.action === "handshake") ours = a.at; return a.q.action === "create_link" && (back ? a.at - ours >= back : a.at >= after && ours < after) ? { status: 403, body: "" } : undefined; }); };
add("one channel is refused ten times: no sign-in", [s(0, "movies", list(1)), ...Array.from({ length: 10 }, (_, i) => s(1000 + i * 9000, "play", { cmd: CH }))], usual((a) => (a.q.action === "create_link" ? { status: 403, body: "" } : undefined)), { row: undefined });
add("another device takes the session: the second question signs in", [s(0, "movie_link", film(1)), s(60_000, "play", { cmd: CH }), s(62_000, "play", { cmd: CH }), s(65_000, "movie_link", film(2)), s(66_000, "play", { cmd: CH })], taken(50_000), { row: undefined });
add("two devices fight over the session: one sign-in in 30 s", taps(100, 0, 1500), taken(0, 5000), { row: undefined });
add("forbidden titles in a row: signing in does not help, so ever less often", taps(100, 0, 10_000), usual((a) => (a.q.action === "create_link" ? { status: 403, body: "" } : undefined)), { row: undefined });
add("forbidden titles among others: no sign-in", taps(60, 0, 1500), usual((a) => (a.q.action === "create_link" && a.n % 2 ? { status: 403, body: "" } : undefined)), { row: undefined });
add("the breaker opens while others wait for their turn", Array.from({ length: 12 }, (_, i) => s(0, "movie_link", film(100 + i))), usual((a) => (a.q.action === "create_link" ? { status: 500, body: "" } : undefined)));

// The hour is over, or the server was started again: what is known is renewed, not made anew.
const HOUR = 3_700_000;
const NO_TOKEN = j({ js: { msg: "no" }, text: "query counter: 1" });
const guide = (at: number) => [1, 2, 3].map((id) => s(at, "epg", { id: String(id) }, true));
add("an hour without use, then the guide", [s(0, "movie_link", film(1)), ...guide(HOUR)], usual(), { row: undefined });
add("an hour without use, and the renewal is refused", [s(0, "movie_link", film(1)), ...guide(HOUR)], usual((a) => (a.at > 60_000 && a.q.action === "get_profile" && a.as === "first session" ? REFUSED : undefined)), { row: undefined });
add("an hour without use, and the portal is away", [s(0, "movie_link", film(1)), ...[0, 20, 40, 60, 140].map((n) => s(HOUR + n * 1000, "movie_link", film(2 + n)))], usual((a) => (a.at >= HOUR && a.at < HOUR + 50_000 ? { status: 502, body: "" } : undefined)), { row: undefined });
add("an hour without use, the renewal refused, and a handshake without a token", [s(0, "movie_link", film(1)), ...[0, 31, 95].map((n) => s(HOUR + n * 1000, "movie_link", film(2 + n)))], usual((a) => (a.at < 60_000 ? undefined : a.q.action === "get_profile" && a.as === "first session" ? REFUSED : a.q.action === "handshake" && a.at < HOUR + 90_000 ? NO_TOKEN : undefined)), { row: undefined });
add("a handshake without a token twice, then with one", [0, 10, 31, 40, 95, 100].map((n) => s(n * 1000, "movie_link", film(1 + n))), usual(only("handshake", NO_TOKEN, NO_TOKEN, undefined)), { row: undefined });
add("started again after a day", [s(0, "movie_link", film(1)), ...guide(1000)], usual(), { noted: { ago: 24 * 3600_000 } });
add("started again after a day, and the portal has forgotten the session", [s(0, "movie_link", film(1)), ...guide(1000)], usual((a) => (a.as === ROW ? REFUSED : undefined)), { noted: { ago: 24 * 3600_000 } });
add("started again after ten minutes", [s(0, "movie_link", film(1)), s(49 * MIN, "movie_link", film(2)), s(51 * MIN, "movie_link", film(3))], usual(), { noted: { ago: 10 * MIN } });
add("started again, and the stored session is another device's", [s(0, "movie_link", film(1))], usual(), { noted: { ago: MIN, device: "of another one" } });
add("an admin's new token, but the handshake gives none: the session there was goes on", [s(0, "movie_link", film(1)), s(1000, "new_token"), s(2000, "movie_link", film(2)), s(40_000, "new_token"), s(41_000, "movie_link", film(3))], usual(only("handshake", NO_TOKEN)), { noted: { ago: MIN } });

const forbidden = (a: Asked) => a.q.action === "create_link" && a.q.cmd?.includes("file_2.");
add("a dead session answered with a page: given up after three renewals", [s(0, "movie_link", film(1)), ...[0, 180, 360, 540].map((n) => s(HOUR + n * 1000, "movie_link", film(3 + n)))], usual((a) => (a.at > 60_000 && a.q.action === "get_profile" && a.as === "first session" ? HTML : undefined)), { row: undefined });
add("a session that nobody answers for is not given up", [s(0, "movie_link", film(1)), ...[0, 180, 360, 540, 720].map((n) => s(HOUR + n * 1000, "movie_link", film(3 + n)))], usual((a) => (a.at > 60_000 && a.at < HOUR + 700_000 ? { fail: "ETIMEDOUT" } : undefined)), { row: undefined });
add("a forbidden title in an older session, and a handshake without a token: the others play on", [s(0, "movie_link", film(1)), s(6 * MIN, "movie_link", film(2)), s(7 * MIN, "movie_link", film(3))], usual((a) => (forbidden(a) ? { status: 403, body: "" } : a.at > 0 && a.q.action === "handshake" ? NO_TOKEN : undefined)), { row: undefined });
add("a dead session, and a handshake without a token", [s(0, "movie_link", film(1)), s(6 * MIN, "movie_link", film(2)), s(7 * MIN, "movie_link", film(3))], usual((a) => (a.at > 60_000 && a.as === "first session" ? REFUSED : a.at > 0 && a.at < 7 * MIN && a.q.action === "handshake" ? NO_TOKEN : undefined)), { row: undefined });
add("an older session, a handshake without a token, and no answer about the session", [s(0, "movie_link", film(1)), s(6 * MIN, "movie_link", film(2)), s(7 * MIN, "movie_link", film(3))], usual((a) => (forbidden(a) ? { status: 403, body: "" } : a.at > 60_000 && a.at < 7 * MIN ? (a.q.action === "handshake" ? NO_TOKEN : { status: 502, body: "" }) : undefined)), { row: undefined });

// ---- where Rust does better ------------------------------------------------------------------
/** One of Node's requests: its place in this sequence, or in another. */
type Ref = number | [string, number];
/** [when, whose address and answer it has, the token it carries, what is otherwise: a change of the
 *  address, another request's answer]. */
type Asks = [number, Ref, string, { change?: [string, string]; reply?: Ref }?][];
/** `outbound`: how many more (or fewer) of each. `more`: only these actions may be asked for more often than
 *  Node does. `instead`: only how often Node asks is recorded (`asked`); that test of
 *  provider_stalker_tests.rs says what Rust does. */
interface Better { why: string; more?: Record<string, number>; /** So many of Node's requests are as they are. */ first?: number; asks?: Asks; ends?: Record<number, any>; row_after?: string[]; metrics?: any[]; outbound?: Record<string, number>; links?: Record<string, [number, number]>; pace?: any[]; instead?: string }
const ONE = "first session", TWO = "second session", HAND = "Bearer";
const NEWEST = "a queued request takes the token when it goes out, so it does not ask with the one refused meanwhile";
const RENEWS = "the hour is over by then, so the session is renewed";
const PAGE = "something else than a list is kept for a minute, not for ten or for six hours, so it is asked for once more";
const DEVICE = "a session belongs to one device: another one's is not tried";
const HS = "portal stb/handshake", PROFILE = "portal stb/get_profile", LIST = "portal vod/get_ordered_list";
/** The call that renews the stored session, and the change that gives a request the number it then has. */
const RENEWAL: Ref = ["renewing fails, so a handshake", 0], ITS_ANSWER: Ref = ["signing in: as usual", 1];
const NUMBERED: [string, string] = ["&uid=&", "&uid=77&"];
const once: Better = { why: NEWEST, asks: [[0, 0, ROW], [40, 1, HAND], [80, 2, ONE], [1040, 3, ONE], [2080, 4, ONE]] };
const each = (metrics: any[]): Better => ({
  why: `${NEWEST}; the session is new, so the second question is refused for itself`,
  asks: [[0, 0, ROW], [40, 1, HAND], [80, 2, ONE], [1040, 3, ONE], [2080, 4, ONE]], ends: { 1: { at: 1080 } }, metrics, outbound: { [LIST]: -1 },
});
const again = (metrics: any[], reply?: Ref): Better => ({ why: PAGE, asks: [[0, 0, ROW], [400_000, 0, ROW, reply === undefined ? {} : { reply }]], ends: { 1: { at: 400_040 } }, metrics, outbound: { [LIST]: 1 }, more: { get_ordered_list: 1 } });
const TWICE = [["movie", true, null, 2]];
const better: Record<string, Better> = {
  "in the background: the token refused once": once,
  "in the background: refused in quotes": once,
  "in the background: 401 once": once,
  "in the background: 403 once": once,
  "in the background: the token refused, and the next": each([["movie", false, null, 2], ["movie", true, null, 3]]),
  "in the background: 401 always": each([["movie", false, null, 3]]),
  "in the background: 403 always": each([["movie", false, null, 3]]),
  "the background is refused, signs in, goes on": {
    why: NEWEST, asks: [[0, 0, ROW], [40, 1, HAND], [80, 2, ONE], [1040, 6, ONE], [2080, 7, ONE], [3120, 5, ONE]],
    ends: { 0: { at: 3160 }, 1: { at: 1080 }, 2: { at: 2120 } }, metrics: [["movie", true, null, 4]], outbound: { [LIST]: -2 },
  },
  "a list: refused in other words": { ...again(TWICE, ["a list: 429 once", 1]), ends: { 1: { at: 400_040, ok: ["a list: 429 once", 0] } } },
  "a list: a page instead of JSON": again(TWICE),
  "a list: nothing": again(TWICE),
  "a list: null": again(TWICE),
  "a page instead of a list is kept too": {
    why: PAGE, asks: [[0, 0, ROW], [1_000_000, 0, ROW, { reply: ["asked for channel_groups 0", 0] }]],
    ends: { 1: { at: 1_000_040, ok: ["asked for channel_groups 0", 0] } }, metrics: [["live", true, null, 2]], outbound: { "portal itv/get_genres": 1 }, more: { get_genres: 1 },
  },
  "the breaker opens while others wait for their turn": {
    why: "five failures open it, so none of those who wait is sent; Node gives five places on before it counts", first: 5, asks: [],
    ends: Object.fromEntries([5, 6, 7, 8, 9, 10, 11].map((i) => [i, { at: 40, failed: undefined, down: true }])),
    metrics: [["movie", false, null, 5]], outbound: { "portal vod/create_link": -5 }, links: { movie: [5, 5] },
  },
  "a person joins what the background asks": {
    why: "a person does not wait for the background's line, and the background takes that answer", asks: [[0, 0, ROW], [500, 2, ROW], [1040, 1, ROW]],
    ends: { 2: { at: 2080 }, 3: { at: 540 } },
  },
  "the background: 429 for a day is half an hour": {
    why: `a portal may ask for a day; ${RENEWS}`,
    asks: [[0, 0, ROW], [1040, 1, ROW], [86_401_080, RENEWAL, ROW, { reply: ITS_ANSWER }], [86_401_120, 2, ROW, { change: NUMBERED }], [86_403_160, 3, ROW, { change: NUMBERED }]],
    ends: { 1: { at: 86_403_200 }, 2: { at: 86_401_160 } }, outbound: { [PROFILE]: 1 }, more: { "to sign in": 1 },
  },
  "another profile": {
    why: DEVICE, asks: [[0, 0, ROW], [1100, 2, HAND], [1140, 3, ONE], [1180, ["another profile", 5], ONE], [1200, 4, ONE]],
    ends: { 2: { at: 1220 }, 3: { at: 1240 } }, metrics: [["live", true, null, 2], ["movie", true, null, 1]], outbound: { "portal itv/get_all_channels": -1 },
  },
  "another profile is not slowed by the first one's 429": {
    why: `nothing more goes to the old portal, and ${DEVICE}`,
    asks: [[0, 0, ROW], [6000, ["another profile", 2], HAND], [6040, ["another profile", 3], ONE], [6080, 5, ONE], [7120, 6, ONE]],
    ends: { 0: { at: 902_040, failed: null }, 1: { at: 900_040, failed: null }, 3: { at: 6120 }, 4: { at: 7160 } }, row_after: [ONE], metrics: TWICE,
    outbound: { "stream or other": -11, [LIST]: -2 }, pace: [[2000, 0, 1], [1000, 0, 0]],
  },
  "a wrong MAC corrected while the handshake is under way": {
    why: "who asked for the old device is not answered by the new one's portal", asks: [[0, 0, HAND], [25, 1, HAND], [65, 2, TWO], [105, 3, TWO], [220, 5, TWO]],
    ends: { 0: { at: 20, ok: undefined, failed: null }, 2: { at: 145 } }, metrics: TWICE, links: { movie: [2, 0] }, outbound: { "portal vod/create_link": -1 },
  },
  "a wrong MAC corrected while the profile is asked for": {
    why: "who asked for the old device is not answered by the new one's portal", asks: [[0, 0, HAND], [40, 1, ONE], [65, 2, HAND], [105, 3, TWO], [145, 4, TWO], [260, 6, TWO]],
    ends: { 0: { at: 60, ok: undefined, failed: null }, 2: { at: 185 } }, metrics: TWICE, links: { movie: [2, 0] }, outbound: { "portal vod/create_link": -1 },
  },
  "an hour away, then 502 for two minutes, then back": { why: "a request is not tried again with a token whose hour ended meanwhile", instead: "after_an_outage_a_viewer_plays_within_two_minutes" },
  "an hour away, then a maintenance page for two minutes, then back": { why: "a request is not tried again with a token whose hour ended meanwhile", instead: "after_an_outage_a_viewer_plays_within_two_minutes" },
};

// ---- run -------------------------------------------------------------------------------------
async function main() {
  const { default: axios, AxiosError } = await import("axios");
  const { initDB } = await import("@/db");
  await initDB();
  const { initialConfig } = await import("@/config/server");
  const settings = await import("@/config/settings");
  const { httpClient } = await import("@/streaming/httpClient");
  const { StalkerAPI, stalkerApi } = await import("@/providers/stalker");
  const { scopeProvider } = await import("@/providers/profileIds");
  const { inBackground, portalPaceState, resetPortalPaceForTests } = await import("@/services/portalPace");
  const { countAxios, outboundStats } = await import("@/services/outboundTraffic");
  const { requestMetrics } = await import("@/services/RequestMetrics");
  const { linkTimingSummary } = await import("@/services/linkTimings");
  const { cmdPlayerV2 } = await import("@/streaming/cmdPlayer");
  const { isProviderDown } = await import("@/streaming/providerDown");
  const { setActiveSlot } = await import("@/config/profileSlots");
  const { Token } = await import("@/models/Token");
  const { SystemConfig } = await import("@/models/SystemConfig");
  const { encryptSecret } = await import("@/auth/crypto");
  await import("p-limit");
  countAxios(httpClient);
  const pending = { n: 0 };
  for (const name of ["findOne", "destroy", "create"] as const) {
    const real = (Token as any)[name].bind(Token);
    (Token as any)[name] = async (...a: any[]) => { pending.n++; try { return await real(...a); } finally { pending.n--; } };
  }
  const realFind = (SystemConfig as any).findByPk.bind(SystemConfig);
  (SystemConfig as any).findByPk = async (...a: any[]) => { pending.n++; try { return await realFind(...a); } finally { pending.n--; } };
  const usualProfile = { ...initialConfig, hostname: "portal.invalid", port: 80, contextPath: "stalker_portal", mac: "00:1A:79:00:00:01", stbType: "MAG254", providerType: "stalker" as const };
  Math.random = () => 0.5;
  const metrics = meter(requestMetrics);
  const knobKeys = ["providerTimeoutMs", "apiRetries", "portalBackgroundGapMs", "cbFailureThreshold", "cbFailureWindowMs", "cbCooldownMs"];
  const usualKnobs = Object.fromEntries(knobKeys.map((k) => [k, settings.setting<number>(k as any)]));

  const wire = standIn(axios, AxiosError, httpClient);

  await settle(pending);
  ourClock();
  const out: any[] = [];
  const names = new Set<string>();
  for (const sequence of sequences) {
    if (names.has(sequence.name)) throw new Error(`twice: ${sequence.name}`);
    names.add(sequence.name);
    const begun = clock.begin();
    metrics.length = 0;
    resetPortalPaceForTests();
    for (const key of Object.keys(initialConfig)) delete (initialConfig as any)[key];
    Object.assign(initialConfig, usualProfile, sequence.profile);
    let slot = sequence.slot ?? 0;
    setActiveSlot(slot);
    await Token.destroy({ where: {} });
    if (sequence.row) await Token.create({ token: sequence.row, isValid: true });
    await SystemConfig.destroy({ where: { key: "stalker_session" } });
    if (sequence.noted) {
      const device = sequence.noted.device ?? (StalkerAPI.prototype as any).device.call({ getBaseUrl: StalkerAPI.prototype.getBaseUrl });
      const note = { device, token: sequence.row, uid: "77", random: "r1", br: false, at: begun - sequence.noted.ago };
      await SystemConfig.upsert({ key: "stalker_session", value: { enc: encryptSecret(JSON.stringify(note)) } });
    }
    const knobs = { ...usualKnobs, ...sequence.knobs };
    for (const k of knobKeys) await settings.saveSetting(k as any, (knobs as any)[k]);
    // A date in Retry-After was written for START.
    const shift = begun - START;
    const wrote = sequence.portal ?? usual();
    const asks = wire.answer((a) => { const r = wrote(a); return r.retry && /GMT$/.test(r.retry) ? { ...r, retry: new Date(Date.parse(r.retry) + shift).toUTCString() } : r; });
    const api: any = new StalkerAPI();
    api.loadTokenFromDB();
    (stalkerApi as any).getChannelLink = (...a: any[]) => api.getChannelLink(...a);
    let provider: any = scopeProvider(api, slot);
    const before = outboundStats().thisHour;
    await settle(pending);
    const linkArgs = ({ series, id, download, cmd }: any) => ({ series, id: Number(id), download: Number(download ?? 0), cmd: cmd || undefined });
    const run = (op: string, a: any = {}): Promise<unknown> => {
      switch (op) {
        case "channel_groups": return provider.getChannelGroups();
        case "channels": return provider.getChannels();
        case "movie_groups": return provider.getMoviesGroups();
        case "series_groups": return provider.getSeriesGroups();
        case "channel_link": return provider.getChannelLink(a.cmd, a.start, a.end);
        case "epg": return provider.getEPG(a.id, a.date);
        case "movies": return provider.getMovies(a);
        case "series": return provider.getSeries(a);
        case "movie_link": return provider.getMovieLink(linkArgs(a));
        case "series_link": return provider.getSeriesLink(linkArgs(a));
        case "vod_link": return provider.getVodLinkByCmd(a.cmd, a.series);
        case "expiry": return provider.getExpiry();
        case "token": return provider.getToken(a.refresh);
        case "new_token": return provider.fetchNewToken().then((t: any) => t.token);
        case "clear": provider.clearCache(); return Promise.resolve(null);
        case "idle": return Promise.resolve(provider.isIdle(a.ms));
        case "play": return (a.start === undefined ? cmdPlayerV2(a.cmd) : cmdPlayerV2(a.cmd, a.start, a.end)).then((url) => (typeof url === "string" && url ? url : null));
        case "switch":
          Object.assign(initialConfig, a.profile);
          slot = a.slot; setActiveSlot(slot);
          api.clearCache(); api.loadTokenFromDB();
          provider = scopeProvider(api, slot);
          return Promise.resolve(null);
        default: throw new Error(op);
      }
    };
    const ends = await play(sequence.name, sequence.steps, (step) => (step.bg ? inBackground(() => run(step.op, step.args)) : run(step.op, step.args)), isProviderDown, pending);
    const after = outboundStats().thisHour;
    const outbound = Object.fromEntries(Object.entries(after).map(([k, n]) => [k, n - ((before as any)[k] ?? 0)]).filter(([, n]) => n).sort(([a], [b]) => (a < b ? -1 : 1)));
    const rows = (await Token.findAll()).map((t) => t.token);
    const times = linkTimingSummary(clock.now() - begun + 1);
    out.push({
      name: sequence.name, begun, ...(sequence.profile ? { profile: sequence.profile } : {}), ...(sequence.slot ? { slot: sequence.slot } : {}), row: sequence.row ?? null, ...(sequence.noted ? { noted: sequence.noted } : {}),
      ...(sequence.knobs ? { knobs: sequence.knobs } : {}), steps: sequence.steps, asks, ends, row_after: rows,
      metrics: metrics.told(),
      outbound, links: Object.fromEntries(Object.entries(times).map(([k, v]) => [k, [v.n, v.failed]])), pace: portalPaceState().map((p) => [p.gapMs, p.pausedForMs, p.strikes]),
    });
  }
  const texts = readTexts(out, asksOf);
  const placeOf = (text: string) => { const at = texts.indexOf(text); return at < 0 ? texts.push(text) - 1 : at; };
  for (const [name, { first = 0, asks, ends, outbound, ...rest }] of Object.entries(better)) {
    const named = (n: string) => out.find((c) => c.name === n) ?? (() => { throw new Error(`no such sequence: ${n}`); })();
    const one = named(name);
    const at = (ref: Ref) => (typeof ref === "number" ? one.asks[ref] : named(ref[0]).asks[ref[1]]);
    one.rust = { ...rest };
    if (!asks) {
      // Its hundreds of requests need not be here, only how many there are.
      one.asked = {};
      for (const ask of one.asks) { const action = /[?&]action=(\w+)/.exec(texts[ask.to])![1]; one.asked[action] = (one.asked[action] ?? 0) + 1; }
      for (const what of Object.keys(one)) if (!["name", "asked", "rust"].includes(what)) delete one[what];
      continue;
    }
    one.rust.asks = one.asks.slice(0, first).concat(asks.map(([when, ref, as, { change, reply } = {}]) => {
      const text = texts[at(ref).to];
      if (change && !text.includes(change[0])) throw new Error(`${name}: nothing to change at ${when}`);
      return { ...(reply === undefined ? at(ref) : at(reply)), at: when, to: placeOf(change ? text.replace(change[0], change[1]) : text), as };
    }));
    one.rust.ends = one.ends.map((end: any, i: number) => {
      const other = { ...ends?.[i] };
      if (Array.isArray(other.ok)) other.ok = named(other.ok[0]).ends[other.ok[1]].ok;
      return { ...end, ...other };
    });
    if (outbound) one.rust.outbound = Object.fromEntries([...new Set([...Object.keys(one.outbound), ...Object.keys(outbound)])].map((k) => [k, (one.outbound[k] ?? 0) + (outbound[k] ?? 0)]).filter(([, n]) => n));
  }
  // Another file, to compare before the recording is replaced.
  const file = process.argv[2] ?? path.join(here, "provider-stalker.json");
  fs.writeFileSync(file, `{"texts":[\n${texts.map((t) => JSON.stringify(t)).join(",\n")}\n],\n"sequences":[\n${out.map((c) => JSON.stringify(c)).join(",\n")}\n]}\n`);
  console.log(`${out.length} sequences, ${out.reduce((n, c) => n + (c.asks?.length ?? 0), 0)} requests, ${Math.round(fs.statSync(file).size / 1024)} KB`);
  process.exit(0);
}
void main().catch((e) => { console.error(e); process.exit(1); });
