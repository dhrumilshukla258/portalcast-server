// The online lists fetched by the Rust front door, for a Home made here (content/onlineFromRust.ts).
import test from "node:test";
import assert from "node:assert/strict";
import { onlineListsOf } from "../src/content/onlineFromRust";
import { mustLoad } from "../src/content/sports";
import type { HomeOnline } from "../src/infra/homeOnline";

const chart = (key: string, more: Partial<HomeOnline["countries"][string]["lists"][number]> = {}) => ({ key, title: key, tmdb: [], names: [], ...more });

test("a Home gets its countries' lists in the order it has them when they are fetched here", () => {
  const message: HomeOnline = {
    tzOffsetMin: 0,
    chartCountry: "US",
    trending: { at: 1, value: { movie: [5], series: [6] } },
    netflix: { at: 1, lists: { US: chart("netflix:US", { names: [["movie", "N"]] }), FR: chart("netflix:FR") } },
    countries: { IN: { at: 1, lists: [chart("cinema:IN", { tmdb: [["movie", 7]] })] }, US: { at: 1, lists: [chart("cinema:US")] } },
    onAir: { at: 1, list: chart("onair", { tmdb: [["series", 8]] }) },
  };
  const { trending, charts } = onlineListsOf(message, ["US", "IN"]);
  assert.deepEqual(trending, { movie: [5], series: [6] });
  assert.deepEqual(charts.map((c) => c.key), ["netflix:US", "cinema:US", "cinema:IN", "onair"]);
  assert.deepEqual(charts[0].names, [{ kind: "movie", name: "N" }]);
  assert.deepEqual(charts[2].tmdb, [{ kind: "movie", id: 7 }]);
});

test("nothing fetched yet is nothing", () => {
  const empty: HomeOnline = { tzOffsetMin: 0, chartCountry: "US", trending: null, netflix: null, countries: {}, onAir: null };
  assert.deepEqual(onlineListsOf(empty, ["US"]), { trending: null, charts: [] });
});

test("Sports left to this server loads again when nobody here does it every hour", () => {
  const HOUR = 3600_000, now = 100 * HOUR;
  const loaded = { updatedAt: now - 2 * HOUR, settingsChanged: false, hasAll: true, hourlyElsewhere: true };
  assert.equal(mustLoad(loaded, now), true);
  assert.equal(mustLoad({ ...loaded, hourlyElsewhere: false }, now), false);
  assert.equal(mustLoad({ ...loaded, updatedAt: now - HOUR }, now), false);
  assert.equal(mustLoad({ ...loaded, hourlyElsewhere: false, hasAll: false }, now), true);
  assert.equal(mustLoad({ ...loaded, hourlyElsewhere: false, updatedAt: 0 }, now), true);
});
