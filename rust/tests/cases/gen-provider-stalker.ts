// Writes rust/tests/cases/provider-stalker.json: what the Stalker client asks a portal, in order and to
// the millisecond, and what it makes of the answers, for rust/src/provider_stalker.rs.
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
// Run: npx tsx rust/tests/cases/gen-provider-stalker.ts
import fs from "fs";
import os from "os";
import path from "path";
import crypto from "crypto";

process.env.SQLITE_DB_PATH = fs.mkdtempSync(path.join(os.tmpdir(), "pc-gen-provider-stalker-"));
process.env.JWT_SECRET = crypto.randomBytes(24).toString("hex");
process.env.LOG_LEVEL = "silent";
for (const name of ["PROVIDER_TIMEOUT", "API_RETRIES", "API_TIMEOUT", "PORTAL_BACKGROUND_GAP_MS", "CB_FAILURE_THRESHOLD", "CB_FAILURE_WINDOW_MS", "CB_COOLDOWN_MS", "PORTALCAST_FRONT_TOKEN", "STALKER_HOST", "STALKER_PORT", "STALKER_PATH", "STALKER_MAC", "STALKER_STB"]) delete process.env[name];
const here = path.dirname(new URL(import.meta.url).pathname.replace(/^\/([A-Za-z]:)/, "$1"));

// ---- the clock -------------------------------------------------------------------------------
const START = 1_800_000_000_000;
let now = START;
let seq = 0;
let timers: { at: number; seq: number; run: () => void; every?: number }[] = [];
const realImmediate = setImmediate;
let pendingDb = 0;
const settle = async () => {
  for (let i = 0; i < 6 || pendingDb > 0; i++) await new Promise<void>((r) => realImmediate(r));
};
function ourClock() {
  Date.now = () => now;
  const add = (run: () => void, ms: number, every?: number) => {
    const timer = { at: now + Math.max(0, Math.floor(ms || 0)), seq: seq++, run, every, unref() { return this; }, ref() { return this; }, [Symbol.toPrimitive]() { return this.seq; } };
    timers.push(timer);
    return timer;
  };
  const drop = (timer: any) => { timers = timers.filter((t) => t !== timer); };
  (globalThis as any).setTimeout = (run: any, ms = 0, ...a: any[]) => add(() => run(...a), ms);
  (globalThis as any).setInterval = (run: any, ms = 0, ...a: any[]) => add(() => run(...a), ms, ms);
  (globalThis as any).clearTimeout = drop;
  (globalThis as any).clearInterval = drop;
}

// ---- the stand-in portal ---------------------------------------------------------------------
type Reply = { status?: number; body?: string; retry?: string; after?: number; fail?: string };
interface Asked { at: number; to: string; as: string; q: Record<string, string>; n: number; same: number }
type Portal = (asked: Asked) => Reply;

const FAILS: Record<string, [string, string, boolean?]> = {
  ECONNRESET: ["socket hang up", "ECONNRESET"],
  ECONNREFUSED: ["connect ECONNREFUSED 203.0.113.5:80", "ECONNREFUSED"],
  ENOTFOUND: ["getaddrinfo ENOTFOUND portal.invalid", "ENOTFOUND"],
  ETIMEDOUT: ["connect ETIMEDOUT 203.0.113.5:80", "ETIMEDOUT"],
  EHOSTUNREACH: ["connect EHOSTUNREACH 203.0.113.5:80", "EHOSTUNREACH"],
  // The answer began and its connection ended.
  CUT: ["stream has been aborted", "ERR_BAD_RESPONSE", true],
  ERR_ADDRESS_REFUSED: ["portal.invalid is this machine", "ERR_ADDRESS_REFUSED"],
  HPE_INVALID_CONSTANT: ["Parse Error: Expected HTTP/", "HPE_INVALID_CONSTANT"],
};

const j = (value: unknown, more: Partial<Reply> = {}): Reply => ({ body: JSON.stringify(value), ...more });
const REFUSED: Reply = { body: "Authorization failed." };
const HTML: Reply = { body: "<html><body>503 \"busy\"</body></html>\n" };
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
interface Step { at: number; op: string; args?: any; bg?: boolean }
interface Sequence { name: string; profile?: Record<string, unknown>; slot?: number; row?: string; knobs?: Record<string, number>; portal?: Portal; steps: Step[] }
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
const failures: [string, () => (a: Asked) => Reply | undefined][] = [
  ["the token refused once", () => first(REFUSED)], ["the token refused, and the next", () => always(REFUSED)],
  ["refused in quotes", () => first({ body: "\"Authorization failed. Again\"" })], ["refused in other words", () => first({ body: "authorization failed." })],
  ["401 once", () => first({ status: 401, body: "" })], ["401 always", () => always({ status: 401, body: "" })],
  ["403 once", () => first({ status: 403, ...HTML })], ["403 always", () => always({ status: 403, ...HTML })],
  ["429 once", () => first({ status: 429, body: "" })], ["429 always", () => always({ status: 429, body: "", retry: "90" })],
  ["404", () => always({ status: 404, body: "not here" })], ["500", () => always({ status: 500, body: "" })], ["503 once", () => first({ status: 503, ...HTML })],
  ["204", () => always({ status: 204, body: "" })],
  ["a page instead of JSON", () => always(HTML)], ["nothing", () => always({ body: "" })], ["null", () => always({ body: "null" })],
  ["hung up once", () => first({ fail: "ECONNRESET" })], ["hung up always", () => always({ fail: "ECONNRESET" })],
  ["no connection", () => always({ fail: "ECONNREFUSED" })], ["no such name", () => always({ fail: "ENOTFOUND" })],
  ["no way there once", () => first({ fail: "EHOSTUNREACH" })], ["the connection times out", () => always({ fail: "ETIMEDOUT" })],
  ["cut short", () => always({ fail: "CUT" })], ["not HTTP", () => always({ fail: "HPE_INVALID_CONSTANT" })],
  ["an address not allowed", () => always({ fail: "ERR_ADDRESS_REFUSED" })],
  ["too slow", () => always({ after: 500_000, ...j({ js: [] }) })], ["slow, but in time", () => always({ after: 119_000, ...j({ js: [] }) })],
];
for (const [name, over] of failures) {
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
add("another profile is not slowed by the first one's 429", [...pages(2), s(5000, "switch", { slot: 1, profile: OTHER }), ...pages(2, 1, 6000)], usual((a) => (isMain(a) && a.to.includes("portal.invalid") ? { status: 429, body: "", retry: "900" } : undefined)), { knobs: { portalBackgroundGapMs: 1000 } });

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
  await import("p-limit");
  countAxios(httpClient);
  for (const name of ["findOne", "destroy", "create"] as const) {
    const real = (Token as any)[name].bind(Token);
    (Token as any)[name] = async (...a: any[]) => { pendingDb++; try { return await real(...a); } finally { pendingDb--; } };
  }
  const usualProfile = { ...initialConfig, hostname: "portal.invalid", port: 80, contextPath: "stalker_portal", mac: "00:1A:79:00:00:01", stbType: "MAG254", providerType: "stalker" as const };
  Math.random = () => 0.5;
  const metrics: any[] = [];
  requestMetrics.record = ((category: string, outcome: string, status?: number) => { metrics.push([category, outcome === "success", status ?? null]); }) as any;
  const knobKeys = ["providerTimeoutMs", "apiRetries", "portalBackgroundGapMs", "cbFailureThreshold", "cbFailureWindowMs", "cbCooldownMs"];
  const usualKnobs = Object.fromEntries(knobKeys.map((k) => [k, settings.setting<number>(k as any)]));

  let portal: Portal = usual();
  let asks: any[] = [];
  let seen = new Map<string, number>();
  let begun = 0;
  httpClient.defaults.adapter = (async (config: any) => {
    const to = axios.getUri({ url: config.url, params: config.params });
    const q = Object.fromEntries(new URL(to).searchParams);
    const as = String(config.headers.get("Authorization")).replace(/^Bearer /, "");
    const same = seen.get(to) ?? 0;
    seen.set(to, same + 1);
    const at = now - begun;
    const answer = portal({ at, to, as, q, n: asks.length, same });
    const ask: any = { at, to, as };
    if (answer.fail) ask.fail = answer.fail; else { if ((answer.status ?? 200) !== 200) ask.status = answer.status; ask.body = answer.body ?? ""; }
    if (answer.retry) ask.retry = answer.retry;
    ask.after = answer.after ?? 0;
    asks.push(ask);
    const limit = config.timeout;
    await new Promise((r) => setTimeout(r, Math.min(limit, ask.after)));
    if (ask.after >= limit) throw new AxiosError(`timeout of ${limit}ms exceeded`, "ECONNABORTED", config, {});
    const response: any = { status: answer.status ?? 200, statusText: "", headers: answer.retry ? { "retry-after": answer.retry } : {}, config, request: {}, data: answer.body ?? "" };
    if (answer.fail) {
      const [message, code, answered] = FAILS[answer.fail];
      throw new AxiosError(message, code, config, {}, answered ? response : undefined);
    }
    if (!config.validateStatus(response.status)) throw new AxiosError(`Request failed with status code ${response.status}`, "ERR_BAD_REQUEST", config, {}, response);
    return response;
  }) as any;

  await settle();
  ourClock();
  const out: any[] = [];
  const names = new Set<string>();
  for (const sequence of sequences) {
    if (names.has(sequence.name)) throw new Error(`twice: ${sequence.name}`);
    names.add(sequence.name);
    timers = [];
    now += 3 * 24 * 3600_000; // the hour of the link times is over
    now = START + Math.ceil((now - START) / 1000) * 1000;
    begun = now;
    asks = []; seen = new Map(); metrics.length = 0;
    resetPortalPaceForTests();
    for (const key of Object.keys(initialConfig)) delete (initialConfig as any)[key];
    Object.assign(initialConfig, usualProfile, sequence.profile);
    let slot = sequence.slot ?? 0;
    setActiveSlot(slot);
    await Token.destroy({ where: {} });
    if (sequence.row) await Token.create({ token: sequence.row, isValid: true });
    const knobs = { ...usualKnobs, ...sequence.knobs };
    for (const k of knobKeys) await settings.saveSetting(k as any, (knobs as any)[k]);
    // A date in Retry-After was written for START.
    const shift = begun - START;
    const wrote = sequence.portal ?? usual();
    portal = (a) => { const r = wrote(a); return r.retry && /GMT$/.test(r.retry) ? { ...r, retry: new Date(Date.parse(r.retry) + shift).toUTCString() } : r; };
    const api: any = new StalkerAPI();
    (stalkerApi as any).getChannelLink = (...a: any[]) => api.getChannelLink(...a);
    let provider: any = scopeProvider(api, slot);
    const before = outboundStats().thisHour;
    await settle();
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
    const ends: any[] = sequence.steps.map(() => null);
    const queue = sequence.steps.map((step, i) => ({ ...step, i })).sort((x, y) => x.at - y.at || x.i - y.i);
    let left = queue.length;
    for (;;) {
      await settle();
      if (left === 0) break;
      const next = Math.min(queue.length ? begun + queue[0].at : Infinity, ...timers.map((t) => t.at));
      if (!Number.isFinite(next)) throw new Error(`stuck: ${sequence.name}`);
      now = Math.max(now, next);
      const due = timers.filter((t) => t.at <= now).sort((x, y) => x.at - y.at || x.seq - y.seq);
      timers = timers.filter((t) => t.at > now);
      for (const t of due) { if (t.every) timers.push({ ...t, at: now + t.every }); t.run(); }
      if (due.length) { await settle(); }
      while (queue.length && begun + queue[0].at <= now) {
        const { i, op, args, bg } = queue.shift()!;
        const asked = bg ? inBackground(() => run(op, args)) : run(op, args);
        asked.then(
          (ok) => { ends[i] = { at: now - begun, ok: JSON.stringify(ok ?? null) }; },
          (err: any) => {
            const status = err?.response?.status;
            ends[i] = { at: now - begun, ...(isProviderDown(err) ? { down: true } : { failed: Number.isInteger(status) ? status : null }) };
          },
        ).finally(() => { left--; });
      }
    }
    const after = outboundStats().thisHour;
    const outbound = Object.fromEntries(Object.entries(after).map(([k, n]) => [k, n - ((before as any)[k] ?? 0)]).filter(([, n]) => n).sort(([a], [b]) => (a < b ? -1 : 1)));
    const rows = (await Token.findAll()).map((t) => t.token);
    const counted: Record<string, number> = {};
    for (const m of metrics) counted[JSON.stringify(m)] = (counted[JSON.stringify(m)] ?? 0) + 1;
    const times = linkTimingSummary(now - begun + 1);
    out.push({
      name: sequence.name, begun, ...(sequence.profile ? { profile: sequence.profile } : {}), ...(sequence.slot ? { slot: sequence.slot } : {}), row: sequence.row ?? null,
      ...(sequence.knobs ? { knobs: sequence.knobs } : {}), steps: sequence.steps, asks, ends, row_after: rows,
      metrics: Object.entries(counted).map(([k, n]) => [...JSON.parse(k), n]).sort((a, b) => (JSON.stringify(a) < JSON.stringify(b) ? -1 : 1)),
      outbound, links: Object.fromEntries(Object.entries(times).map(([k, v]) => [k, [v.n, v.failed]])), pace: portalPaceState().map((p) => [p.gapMs, p.pausedForMs, p.strikes]),
    });
  }
  // One text for each thing asked: the addresses repeat.
  const texts: string[] = [];
  const at = new Map<string, number>();
  const kept = (text: string) => { let i = at.get(text); if (i === undefined) { at.set(text, (i = texts.length)); texts.push(text); } return i; };
  for (const one of out) for (const ask of one.asks) {
    // The time the profile call carries: the ask's own, or so many seconds before (a request sent again).
    ask.to = kept(ask.to.replace(/^http:\/\//, "").replace(/([?&]timestamp=)(\d+)/, (_: string, name: string, seconds: string) => `${name}NOW-${Math.floor((one.begun + ask.at) / 1000) - Number(seconds)}`));
    if (ask.body !== undefined) ask.body = kept(ask.body);
  }
  for (const one of out) for (const end of one.ends) if (typeof end.ok === "string") end.ok = kept(end.ok);
  const file = path.join(here, "provider-stalker.json");
  fs.writeFileSync(file, `{"texts":[\n${texts.map((t) => JSON.stringify(t)).join(",\n")}\n],\n"sequences":[\n${out.map((c) => JSON.stringify(c)).join(",\n")}\n]}\n`);
  console.log(`${out.length} sequences, ${out.reduce((n, c) => n + c.asks.length, 0)} requests, ${Math.round(fs.statSync(file).size / 1024)} KB`);
  process.exit(0);
}
void main().catch((e) => { console.error(e); process.exit(1); });
