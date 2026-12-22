// The provider asked by the Rust front door (providers/rust.ts): what goes over the control socket, and
// what its answers become for the routes and jobs here. Nothing asks a provider.
import { test } from "node:test";
import assert from "node:assert/strict";
import { Readable } from "stream";

process.env.LOG_LEVEL = "fatal";
const { RustProvider, portalFile, providerAnswers, providerNotes, takeProfile } = require("../src/providers/rust") as typeof import("../src/providers/rust");
const { inBackground } = require("../src/services/portalPace") as typeof import("../src/services/portalPace");
const { isProviderDown } = require("../src/streaming/providerDown") as typeof import("../src/streaming/providerDown");
const { addFrontOutbound, portalContact, outboundStats } = require("../src/services/outboundTraffic") as typeof import("../src/services/outboundTraffic");
const { linkTimingSummary } = require("../src/services/linkTimings") as typeof import("../src/services/linkTimings");
const { iptvHealth, providerIsMissing } = require("../src/services/portalHealth") as typeof import("../src/services/portalHealth");

const asked: any[] = [];
const provider = (answer: any, slot = 3) => {
  asked.length = 0;
  return new RustProvider(slot, async (method, path, body) => { asked.push([method, path, body]); return answer; });
};

test("a question goes to the front door, with whether the background asks", async () => {
  const p = provider({ ok: { js: { data: [] } }, slot: 3 });
  assert.deepEqual(await p.getMovies({ category: "7", page: 2, token: "a viewer's own" } as any), { js: { data: [] } });
  await inBackground(() => p.getEPG(71 as any, undefined));
  const sent = JSON.parse(JSON.stringify(asked));
  assert.deepEqual(sent, [
    ["POST", "/provider/ask", { op: "movies", args: { category: "7", page: 2 }, background: false }],
    ["POST", "/provider/ask", { op: "epg", args: { id: "71" }, background: true }],
  ]);
});

test("failures are the ones the callers know", async () => {
  await assert.rejects(provider({ down: true }).getChannels(), (e) => isProviderDown(e));
  await assert.rejects(provider({ failed: 429, paused: false }).getChannels(), (e: any) => e.response.status === 429 && !isProviderDown(e));
  await assert.rejects(provider({ failed: null, paused: true }).getChannels(), (e: any) => e.signInPaused === true && e.response === undefined);
  // The profile was switched meanwhile: its ids are another one's.
  await assert.rejects(provider({ ok: { js: [] }, slot: 1 }).getChannelGroups());
  assert.equal(await provider({ ok: true, slot: 0 }).isIdle(5), true);
});

test("the end of an account: a day of the portal's own, or a time", async () => {
  assert.equal(await provider({ ok: "January 1, 2028", slot: 0 }).getExpiry(), "January 1, 2028");
  assert.equal(await provider({ ok: null, slot: 0 }).getExpiry(), null);
  assert.equal(await provider({ ok: { at: 1830000000000 }, slot: 0 }).getExpiry(), new Date(1830000000000).toLocaleString());
});

test("the active profile is told without a MAC, and a failure is a reason", async () => {
  let sent: any;
  assert.equal(await takeProfile("start", async (_m, _p, body) => { sent = body; return { ok: true }; }), null);
  assert.equal(sent.reason, "start");
  assert.equal("mac" in sent.defaults, false);
  assert.equal(await takeProfile("admin", async () => ({ ok: false, why: "mac does not open" })), "mac does not open");
  assert.equal(typeof (await takeProfile("admin", async () => { throw new Error("timed out"); })), "string");
});

test("what an admin has to know is said in plain words", () => {
  const quiet = { portals: [{ gapMs: 1000, pausedForMs: 0, strikes: 0 }], signIn: null, hasNoLocks: false };
  assert.deepEqual(providerNotes(quiet, null), []);
  const notes = providerNotes({ portals: [{ gapMs: 1000, pausedForMs: 60_001, strikes: 1 }], signIn: { forMs: 30_000, why: "refused" }, hasNoLocks: true }, "mac does not open");
  assert.equal(notes.length, 4);
  assert.match(notes[0], /mac does not open/);
  assert.match(notes[1], /waits 1 minute: it refused the account/);
  assert.match(notes[2], /pauses 2 minutes/);
});

test("a portal's file comes as it is; none is null", async () => {
  const answer = (status: number, headers: any, body: string) => async () => Object.assign(Readable.from([body]), { statusCode: status, headers }) as any;
  const found = await portalFile({ id: "5" }, answer(200, { "x-portalcast-ending": "mkv" }, "film"));
  assert.equal(found!.ending, "mkv");
  assert.equal(await portalFile({ id: "5" }, answer(404, {}, `{"error":"no such file"}`)), null);
  await assert.rejects(portalFile({ id: "5" }, answer(502, {}, `{"error":"timed out"}`)), /timed out/);
});

test("whether the provider is there is the front door's to say", async () => {
  assert.equal(await providerAnswers(async () => ({ ok: true, slot: 0 })), true);
  assert.equal(await providerAnswers(async () => ({ ok: false, slot: 0 })), false);
  assert.equal(await providerAnswers(async () => ({ down: true })), false);
});

test("what the front door asked counts here", () => {
  const at = Date.now() - 1000;
  addFrontOutbound({ counts: { "portal itv/create_link": 2 }, portal: [{ category: "live", ok: false, status: 502, n: 2 }], links: [{ kind: "live", ms: 300, ok: true }], portalAnsweredAt: at, portalFailedAt: at + 1 });
  assert.equal(outboundStats().thisHour["portal itv/create_link"], 2);
  assert.deepEqual(portalContact(), { lastAnswer: at, lastFailure: at + 1 });
  assert.equal((linkTimingSummary() as any).live.n, 1);
});

test("without a client in the front door the provider is offline", () => {
  assert.equal(iptvHealth().iptv, "online");
  providerIsMissing(true);
  assert.equal(iptvHealth().iptv, "offline");
  providerIsMissing(false);
  assert.equal(iptvHealth().iptv, "online");
});
