// The online lists sent to the Rust front door (infra/homeOnline.ts, rust/crates/discover/src/home_facts.rs Online).
import { test } from "node:test";
import assert from "node:assert/strict";
import { createRefresher, currentHomeOnline, homeOnlineStamp, wireChart, type RefreshSource } from "../src/infra/homeOnline";

test("before anything is fetched the message says so, and reading it starts no fetch", () => {
  const before = homeOnlineStamp();
  const m = currentHomeOnline();
  assert.deepEqual(Object.keys(m), ["tzOffsetMin", "chartCountry", "trending", "netflix", "countries", "onAir"]);
  assert.equal(m.tzOffsetMin, new Date().getTimezoneOffset());
  assert.equal(m.chartCountry, "US");
  assert.equal(m.trending, null);
  assert.equal(m.netflix, null);
  assert.deepEqual(m.countries, {});
  assert.equal(m.onAir, null);
  assert.equal(homeOnlineStamp(), before);
  assert.equal(JSON.parse(JSON.stringify(m)).trending, null);
});

test("a chart goes over as kind/id and kind/name pairs", () => {
  const c = wireChart({ key: "cinema:IN", title: "In cinemas in India", tmdb: [{ kind: "movie", id: 603 }, { kind: "series", id: 1396 }] });
  assert.deepEqual(c, { key: "cinema:IN", title: "In cinemas in India", tmdb: [["movie", 603], ["series", 1396]], names: [] });
  const n = wireChart({ key: "netflix:IN", title: "On Netflix's Top 10 in India", names: [{ kind: "series", name: "The Night Agent" }] });
  assert.deepEqual(n.names, [["series", "The Night Agent"]]);
  assert.deepEqual(n.tmdb, []);
});

test("the stamp follows the time zone and the default country, small", () => {
  const stamp = homeOnlineStamp();
  assert.ok(stamp.length < 200);
  assert.ok(stamp.startsWith(`${new Date().getTimezoneOffset()}|US|`));
});

// ── keeping the lists fresh (fake clock, stubbed fetches, no network) ──
const H = 3_600_000;
function rig(over: { enabled?: boolean; countries?: Record<string, number> } = {}) {
  const state = { now: 1_000 * H, enabled: over.enabled ?? true, calls: [] as string[], answers: new Map<string, boolean>(), at: new Map<string, number>(), countries: { ...(over.countries ?? {}) } as Record<string, number>, dropped: [] as string[] };
  const mk = (id: string, ttl: number): RefreshSource => ({
    id, ttl, get at() { return state.at.get(id) ?? 0; },
    refresh: async () => { state.calls.push(id); const ok = state.answers.get(id) ?? true; if (ok) state.at.set(id, state.now); return ok; },
  });
  const r = createRefresher({
    now: () => state.now,
    enabled: async () => state.enabled,
    sources: () => [mk("trending", 6 * H), mk("netflix", 24 * H), mk("onair", 12 * H), ...Object.keys(state.countries).map((c) => mk(`country:${c}`, 12 * H))],
    countries: () => state.countries,
    drop: (c) => { state.dropped.push(c); delete state.countries[c]; state.at.delete(`country:${c}`); },
  });
  return { state, r };
}

test("a loaded source is fetched again at 90 percent of its TTL, not before; unloaded ones are left to Node", async () => {
  const { state, r } = rig({ countries: { IN: 1_000 * H } });
  state.at.set("trending", state.now); state.at.set("country:IN", state.now);
  state.now += 5.3 * H; await r.tick();
  assert.deepEqual(state.calls, []);
  state.now += 0.2 * H; await r.tick();
  assert.deepEqual(state.calls, ["trending"]);
  state.now += 5.5 * H; state.countries.IN = state.now; await r.tick();
  assert.deepEqual(state.calls, ["trending", "trending", "country:IN"]);
});

test("nothing is fetched without an active viewer or a TMDB key (enabled false)", async () => {
  const { state, r } = rig({ enabled: false });
  state.at.set("netflix", state.now);
  state.now += 30 * H; await r.tick();
  assert.deepEqual(state.calls, []);
});

test("a failure backs off 15 min, doubling, at most 6 h; success resets", async () => {
  const { state, r } = rig();
  state.at.set("onair", state.now);
  state.now += 11 * H; state.answers.set("onair", false);
  await r.tick(); assert.equal(state.calls.length, 1);
  state.now += 14 * 60_000; await r.tick(); assert.equal(state.calls.length, 1);
  state.now += 2 * 60_000; await r.tick(); assert.equal(state.calls.length, 2);
  state.now += 29 * 60_000; await r.tick(); assert.equal(state.calls.length, 2);
  state.now += 2 * 60_000; await r.tick(); assert.equal(state.calls.length, 3);
  for (let i = 0; i < 8; i++) { state.now += 6 * H + 1; await r.tick(); }
  const before = state.calls.length;
  state.now += 6 * H - 1000; await r.tick(); assert.equal(state.calls.length, before);
  state.now += 2000; state.answers.set("onair", true); await r.tick(); assert.equal(state.calls.length, before + 1);
  state.now += 11 * H; await r.tick(); assert.equal(state.calls.length, before + 2);
});

test("one fetch per source at a time", async () => {
  const state = { now: 1_000 * H, started: 0 };
  let release: (v: boolean) => void = () => {};
  const r = createRefresher({
    now: () => state.now, enabled: async () => true, countries: () => ({}), drop: () => {},
    sources: () => [{ id: "netflix", at: 1, ttl: 24 * H, refresh: () => { state.started++; return new Promise<boolean>((res) => { release = res; }); } }],
  });
  const first = r.tick();
  await new Promise((res) => setImmediate(res));
  await r.tick();
  assert.equal(state.started, 1);
  release(true); await first;
});

test("a country nobody asked for in 7 days is dropped, one asked for is kept", async () => {
  const { state, r } = rig({ countries: { IN: 1_000 * H - 8 * 24 * H, KR: 1_000 * H - 6 * 24 * H } });
  await r.tick();
  assert.deepEqual(state.dropped, ["IN"]);
  assert.deepEqual(Object.keys(state.countries), ["KR"]);
});
